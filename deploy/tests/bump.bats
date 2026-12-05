#!/usr/bin/env bats
# `turpin/hooks/bump`: Cargo.lock's `dp` entry follows the version Turpin writes
# into Cargo.toml after a release.

setup() {
    hook="$BATS_TEST_DIRNAME/../../turpin/hooks/bump"
    cd "$BATS_TEST_TMPDIR"
    cp "$BATS_TEST_DIRNAME/../../Cargo.lock" .
}

@test "only the dp package's version changes" {
    TURPIN_VERSION=7.8.9 run "$hook"
    [ "$status" -eq 0 ]
    diff <(cat "$BATS_TEST_DIRNAME/../../Cargo.lock") Cargo.lock | grep '^[<>]' > changes || true
    [ "$(wc -l < changes)" -eq 2 ]
    [ "$(sed -n 2p changes)" = '> version = "7.8.9"' ]
    grep -A1 -x 'name = "dp"' Cargo.lock | grep -qx 'version = "7.8.9"'
}

@test "no version, or no dp package, exits 2 and changes nothing" {
    run env -u TURPIN_VERSION "$hook"
    [ "$status" -eq 2 ]
    sed -i 's/^name = "dp"$/name = "other"/' Cargo.lock
    cp Cargo.lock before
    TURPIN_VERSION=7.8.9 run "$hook"
    [ "$status" -eq 2 ]
    cmp Cargo.lock before
}
