#!/usr/bin/env bats
# `turpin/hooks/post-deploy`: waits for the first hourly run after a production
# deploy (docs/5.3.7 *What each hook does*). It runs on the controller, in the
# application's checkout, with an ssh that is a script.

load hooks

setup() {
    hooks_setup
    export TURPIN_ROLE=production TURPIN_ENV=production
    # The checkout the hook runs in: its profile names the host's ssh alias.
    mkdir -p "$dir/checkout"
    cat > "$dir/checkout/app-profile.toml" <<'PROFILE'
[hosts.production]
ssh = "prod-alias"
PROFILE
    cd "$dir/checkout"
    export DP_POST_DEPLOY_POLL=30 DP_POST_DEPLOY_WAIT=6600
    # `turpin-host status`: the deploy's `deployed` time, just before the pivot.
    echo '{"outcome":"ok","metadata":{"current":{"n":7,"deployed":"2026-12-04T11:41:00Z"}}}' > "$FAKE_STATUS_JSON"
}

teardown() {
    hooks_teardown
}

# unit N STATE START STATUS: what `systemctl show` says on the Nth read.
unit() {
    printf 'ActiveState=%s\nExecMainStartTimestamp=%s\nExecMainStatus=%s\n' "$2" "$3" "$4" > "$FAKE_UNITS.$1"
}

elapsed() {
    echo $(($(cat "$FAKE_CLOCK") - 1000000000))
}

@test "the test and rehearsal roles pass at once, reading nothing" {
    for role in test rehearsal preview; do
        TURPIN_ROLE=$role hook post-deploy
        [ "$status" -eq 0 ]
    done
    [ ! -e "$FAKE_SSH_LOG" ]
}

@test "production passes where the first run after the deploy exited 0" {
    unit 1 inactive "Fri 2026-12-04 11:55:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 0 ]
    [ "$(elapsed)" -eq 0 ]
}

@test "it reads the host over ssh by the alias the profile names, the deploy's time and the hourly unit of the environment" {
    unit 1 inactive "Fri 2026-12-04 11:55:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 0 ]
    grep -qx "prod-alias turpin-host status dark-portal production --json" "$FAKE_SSH_LOG"
    grep -q "^prod-alias systemctl show --timestamp=utc dp-hourly@production.service" "$FAKE_SSH_LOG"
}

@test "a run that started before the deploy's pivot is not the first run: it waits, and passes on the next" {
    unit 1 inactive "Fri 2026-12-04 11:35:00 UTC" 0
    unit 2 inactive "Fri 2026-12-04 11:35:00 UTC" 0
    unit 3 inactive "Fri 2026-12-04 12:35:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 0 ]
    [ "$(elapsed)" -eq 60 ]
}

@test "a run that exited 75 after the deploy is not the first run either: it waits for the next" {
    unit 1 inactive "Fri 2026-12-04 11:55:00 UTC" 75
    unit 2 inactive "Fri 2026-12-04 12:35:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 0 ]
    [ "$(elapsed)" -eq 30 ]
}

@test "the first run after the deploy that is not a 75 decides: an exit of 3 fails the check" {
    unit 1 inactive "Fri 2026-12-04 11:55:00 UTC" 75
    unit 2 inactive "Fri 2026-12-04 12:35:00 UTC" 3
    hook post-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *"exited 3"* ]]
}

@test "a run still going is waited for, however long it started after the deploy" {
    unit 1 active "Fri 2026-12-04 11:55:00 UTC" 0
    unit 2 inactive "Fri 2026-12-04 11:55:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 0 ]
    [ "$(elapsed)" -eq 30 ]
}

@test "a unit that has run nothing yet is waited for" {
    printf 'ActiveState=inactive\nExecMainStartTimestamp=\nExecMainStatus=0\n' > "$FAKE_UNITS.1"
    unit 2 inactive "Fri 2026-12-04 12:35:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 0 ]
}

@test "a run that started in the same second as the deploy is not after it" {
    unit 1 inactive "Fri 2026-12-04 11:41:00 UTC" 0
    DP_POST_DEPLOY_WAIT=60 hook post-deploy
    [ "$status" -eq 1 ]
}

@test "with no run in the post-deploy wait it exits 1, having waited that long and no longer" {
    unit 1 inactive "Fri 2026-12-04 11:35:00 UTC" 0
    hook post-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *"6600s"* ]]
    [ "$(elapsed)" -ge 6600 ]
    [ "$(elapsed)" -le 6630 ]
}

@test "the wait is the setting, not a number of the hook's own" {
    unit 1 inactive "Fri 2026-12-04 11:35:00 UTC" 0
    DP_POST_DEPLOY_WAIT=100 hook post-deploy
    [ "$status" -eq 1 ]
    [ "$(elapsed)" -ge 100 ]
    [ "$(elapsed)" -le 130 ]
}

@test "a host whose status cannot be read, or has no deploy time, exits 2" {
    FAKE_SSH_FAIL=turpin-host hook post-deploy
    [ "$status" -eq 2 ]
    echo '{"outcome":"ok","metadata":{"current":null}}' > "$FAKE_STATUS_JSON"
    hook post-deploy
    [ "$status" -eq 2 ]
}

@test "a profile with no alias for the environment exits 2" {
    echo '[hosts.other]' > "$dir/checkout/app-profile.toml"
    hook post-deploy
    [ "$status" -eq 2 ]
    rm "$dir/checkout/app-profile.toml"
    hook post-deploy
    [ "$status" -eq 2 ]
}

@test "a unit that cannot be read for a while is waited through, not failed at once" {
    unit 1 inactive "Fri 2026-12-04 12:35:00 UTC" 0
    FAKE_SSH_FAIL=systemctl DP_POST_DEPLOY_WAIT=60 hook post-deploy
    [ "$status" -eq 1 ]
    [ "$(elapsed)" -ge 60 ]
}
