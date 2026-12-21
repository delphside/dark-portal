#!/usr/bin/env bats
# The deploy hooks' settings (docs/5.4.1 *Deploy hook settings*) and the files
# Turpin carries them in (the profile's required hooks, which a release and a
# deploy refuse without, design §8).

load hooks

setup() {
    hooks_setup
}

teardown() {
    hooks_teardown
}

# value NAME: what settings.sh makes NAME, in a shell with none set.
value() {
    run env -i bash -c ". '$hooks/settings.sh'; echo \"\${$1}\""
    [ "$status" -eq 0 ]
}

@test "the deploy window is minutes 40 to 59 and 0 to 10, UTC" {
    value DP_DEPLOY_WINDOW_START
    [ "$output" = 40 ]
    value DP_DEPLOY_WINDOW_END
    [ "$output" = 10 ]
}

@test "the lock wait is 600 seconds and the post-deploy wait 6600" {
    value DP_LOCK_WAIT
    [ "$output" = 600 ]
    value DP_POST_DEPLOY_WAIT
    [ "$output" = 6600 ]
}

@test "the hooks' lock wait equals LOCK_WAIT of src/settings/scheduling.rs" {
    expression=$(sed -n 's/^pub const LOCK_WAIT: Duration = Duration::from_secs(\(.*\));$/\1/p' \
        "$BATS_TEST_DIRNAME/../../src/settings/scheduling.rs")
    [[ "$expression" =~ ^[0-9\ \*]+$ ]]
    value DP_LOCK_WAIT
    [ "$output" -eq $((expression)) ]
}

@test "an environment variable of the same name overrides a setting, for tests" {
    run env -i DP_LOCK_WAIT=5 DP_DEPLOY_WINDOW_START=1 bash -c ". '$hooks/settings.sh'; echo \$DP_LOCK_WAIT \$DP_DEPLOY_WINDOW_START"
    [ "$output" = "5 1" ]
}

@test "the environment's .env never sets one of the hooks' own settings, and its other DP_ variables are read" {
    printf '%s\n' DP_LOCK_WAIT=1 DP_DEPLOY_WINDOW_START=0 DP_ENV_DIR=/elsewhere DP_CUSTOM=yes OTHER=no \
        >> "$dir/etc/test.env"
    run env -i PATH="$PATH" DP_ENV_DIR="$dir/etc" TURPIN_ENV=test bash -c \
        ". '$hooks/common.sh'; load_env; echo \"\$DP_LOCK_WAIT \$DP_DEPLOY_WINDOW_START \$DP_ENV_DIR \$DP_CUSTOM \${OTHER:-unset} \$DP_DATA_DIR\""
    [ "$status" -eq 0 ]
    [ "$output" = "600 40 $dir/etc yes unset $dir/data" ]
}

@test "every hook the profile requires is there and executable, and the settings module is not a hook" {
    for name in $(python3 -c '
import tomllib
with open("'"$BATS_TEST_DIRNAME"'/../../app-profile.toml", "rb") as profile:
    print(*tomllib.load(profile)["release"]["required_hooks"])'); do
        [ -x "$hooks/$name" ] || { echo "$name"; return 1; }
    done
    [ ! -x "$hooks/settings.sh" ]
    [ -x "$hooks/post-deploy" ]
}
