#!/usr/bin/env bats
# `deploy/dp-adhoc` with a docker that is a script: the limits it passes, the
# read-only mounts, the session's own copy of the catalog it opens, and the clear
# failures (docs/5.3.2 *An ad hoc session*), and the image it takes from the run
# folder's `current.env` (docs/5.3.7 *How a job learns its image*). What only a
# real lake shows (DuckLake attached READ_ONLY against the copy, a copy renamed
# over while a session is open, a runaway query stopped while the hourly
# job carries on) is E5's.

bats_require_minimum_version 1.5.0

setup() {
    dir=$BATS_TEST_TMPDIR
    mkdir -p "$dir/bin" "$dir/data/lake/data" "$dir/data/lake/adhoc" "$dir/data/bronze" "$dir/data/state/duckdb-tmp" "$dir/spill-fs/test"
    echo "the single copy" > "$dir/data/lake/adhoc/catalog.sqlite"
    cat > "$dir/bin/docker" <<'DOCKER'
#!/usr/bin/env bash
case "$1" in
    info) exit "${FAKE_INFO_STATUS:-0}" ;;
    run)
        shift
        printf '%s\n' "$@" > "$FAKE_LOG"
        # A new shared copy is renamed over where a test says, as an hour's run
        # does while a session is open; then what the session reads is taken.
        if [ -n "${FAKE_RENAME_OVER:-}" ]; then
            echo "$FAKE_RENAME_OVER" > "$FAKE_SHARED.new" && mv "$FAKE_SHARED.new" "$FAKE_SHARED"
        fi
        # The spill folder is there while the session runs: the one read-write mount.
        for argument in "$@"; do
            case "$argument" in
                */spill-fs/test/adhoc-*:*)
                    [ -d "${argument%%:*}" ] && echo "${argument%%:*}" > "$FAKE_SPILL"
                    [ -f "${argument%%:*}/catalog.sqlite" ] && cat "${argument%%:*}/catalog.sqlite" > "$FAKE_SESSION_COPY"
                    # Whether the session's lock can be taken from outside: not,
                    # while the launcher holds it.
                    if flock -n -x "${argument%%:*}/session.lock" true; then
                        echo free > "$FAKE_LOCK"
                    else
                        echo held > "$FAKE_LOCK"
                    fi
                    ;;
            esac
        done
        exit "${FAKE_RUN_STATUS:-0}"
        ;;
esac
DOCKER
    chmod +x "$dir/bin/docker"
    # The folder is made over to the container's user; a script says to whom.
    cat > "$dir/bin/chown" <<'CHOWN'
#!/usr/bin/env bash
echo "$@" >> "$FAKE_CHOWN"
# Fails every call, or only the nth (FAKE_CHOWN_FAIL_ON): the copy's is the second.
[ -n "${FAKE_CHOWN_FAIL_ON:-}" ] && [ "$(wc -l < "$FAKE_CHOWN")" -eq "$FAKE_CHOWN_FAIL_ON" ] && exit 1
exit "${FAKE_CHOWN_STATUS:-0}"
CHOWN
    chmod +x "$dir/bin/chown"
    # The catalog is copied with `cp`; a script says whether it fails.
    cat > "$dir/bin/cp" <<'CP'
#!/usr/bin/env bash
[ -n "${FAKE_CP_STATUS:-}" ] && exit "$FAKE_CP_STATUS"
exec /bin/cp "$@"
CP
    chmod +x "$dir/bin/cp"
    # The spill filesystem is a mount point and has a size, unless a test says not.
    cat > "$dir/bin/mountpoint" <<'MOUNTPOINT'
#!/usr/bin/env bash
[ -z "${FAKE_NOT_MOUNTED:-}" ]
MOUNTPOINT
    cat > "$dir/bin/df" <<'DF'
#!/usr/bin/env bash
echo "$@" >> "$FAKE_DF"
printf '%s\n' '1B-blocks' "${FAKE_FS_BYTES-3000000000}"
DF
    chmod +x "$dir/bin/mountpoint" "$dir/bin/df"
    export FAKE_DF="$dir/df"
    export FAKE_CHOWN="$dir/chown" FAKE_LOG="$dir/log" FAKE_SPILL="$dir/spill"
    export FAKE_LOCK="$dir/lock" FAKE_SESSION_COPY="$dir/session-copy" FAKE_SHARED="$dir/data/lake/adhoc/catalog.sqlite"
    export PATH="$dir/bin:$PATH"
    # The run folder Turpin keeps for the environment `test`.
    export TURPIN_RUN_DIR="$dir/turpin-run"
    mkdir -p "$TURPIN_RUN_DIR/dark-portal/test"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:current" > "$TURPIN_RUN_DIR/dark-portal/test/current.env"
    echo "changing: deploy 7" > "$TURPIN_RUN_DIR/dark-portal/test/state"
    export DP_ENV_FILE="$dir/test.env" DP_RUN_USER=1000:1000
    export DP_ADHOC_CONTAINER_MEMORY=3g DP_CONTAINER_MEMORY=2g DP_DATA_DIR="$dir/data"
    export DP_CONTAINER_SWAP=1g DP_ADHOC_SPILL_DIR="$dir/spill-fs"
    export DP_ADHOC_MEMORY_LIMIT=4GB DP_ADHOC_THREADS=2
}

adhoc() {
    run "$BATS_TEST_DIRNAME/../dp-adhoc" "$@" < /dev/null
}

@test "the container is bounded by the operating system from the settings" {
    adhoc
    [ "$status" -eq 0 ]
    grep -qx -- '--memory' "$FAKE_LOG"
    grep -qx -- '3g' "$FAKE_LOG"
    run ! grep -qx -- '2g' "$FAKE_LOG"
    grep -qx -- '--oom-score-adj' "$FAKE_LOG"
    grep -qx -- '1000' "$FAKE_LOG"
    grep -qx -- '--pids-limit' "$FAKE_LOG"
    grep -qx -- '256' "$FAKE_LOG"
    grep -x -A1 -- '--memory-swap' "$FAKE_LOG" | grep -qx '4294967296'
    grep -x -A1 -- '--cgroup-parent' "$FAKE_LOG" | grep -qx 'dp.slice'
    grep -qx -- '--cpus' "$FAKE_LOG"
    grep -qx -- '2' "$FAKE_LOG"
    grep -qx -- '--cpu-shares' "$FAKE_LOG"
    grep -qx -- '--network' "$FAKE_LOG"
    grep -qx -- 'none' "$FAKE_LOG"
    grep -qx -- '--entrypoint' "$FAKE_LOG"
    grep -qx -- '1000:1000' "$FAKE_LOG"
}

@test "DuckDB's own limits are set from the settings, locked, and external access is off after the attach" {
    adhoc
    [ "$status" -eq 0 ]
    run ! grep -qx -- '-safe' "$FAKE_LOG"
    spill=$(grep -o "$DP_ADHOC_SPILL_DIR/test/adhoc-[A-Za-z0-9]*" "$FAKE_LOG" | head -n 1)
    grep -qxF "SET allowed_directories = ['$DP_DATA_DIR/lake/data/', '$DP_DATA_DIR/bronze/', '$spill/']" "$FAKE_LOG"
    [ "$(grep -n "^USE lake$" "$FAKE_LOG" | cut -d: -f1)" -lt "$(grep -n "^SET allowed_directories" "$FAKE_LOG" | cut -d: -f1)" ]
    [ "$(grep -n "^SET allowed_directories" "$FAKE_LOG" | cut -d: -f1)" -lt "$(grep -n "enable_external_access" "$FAKE_LOG" | cut -d: -f1)" ]
    [ "$(tail -n 3 "$FAKE_LOG" | head -n 1)" = "SET enable_external_access = false" ]
    grep -qx "SET memory_limit = '4GB'" "$FAKE_LOG"
    grep -qx "SET threads = 2" "$FAKE_LOG"
    [ "$(tail -n 1 "$FAKE_LOG")" = "SET lock_configuration = true" ]
    grep -qx "ATTACH 'ducklake:sqlite:$spill/catalog.sqlite' AS lake (DATA_PATH '$DP_DATA_DIR/lake/data/', READ_ONLY)" "$FAKE_LOG"
    run ! grep -qF "ducklake:sqlite:$DP_DATA_DIR/lake/adhoc" "$FAKE_LOG"
    grep -qx "SET autoinstall_known_extensions = false" "$FAKE_LOG"
}

@test "the lake's data and bronze are mounted read-only, the shared copy's folder is not mounted, and nothing else is" {
    adhoc
    [ "$status" -eq 0 ]
    grep -qx -- "$DP_DATA_DIR/lake/data:$DP_DATA_DIR/lake/data:ro" "$FAKE_LOG"
    grep -qx -- "$DP_DATA_DIR/bronze:$DP_DATA_DIR/bronze:ro" "$FAKE_LOG"
    run ! grep -qF "$DP_DATA_DIR/lake/adhoc" "$FAKE_LOG"
    [ "$(grep -c ':ro$' "$FAKE_LOG")" -eq 2 ]
    run ! grep -q "dp\.lock\|DP_LOCK_FILE" "$FAKE_LOG"
    run ! grep -q -- '--env-file' "$FAKE_LOG"
}

@test "the container is hardened: no capabilities, no new privileges, a read-only root, no network" {
    adhoc
    [ "$status" -eq 0 ]
    grep -x -A1 -- '--cap-drop' "$FAKE_LOG" | grep -qx 'ALL'
    grep -x -A1 -- '--security-opt' "$FAKE_LOG" | grep -qx 'no-new-privileges'
    grep -qx -- '--read-only' "$FAKE_LOG"
    grep -x -A1 -- '--tmpfs' "$FAKE_LOG" | grep -qx '/tmp'
    grep -x -A1 -- '--network' "$FAKE_LOG" | grep -qx 'none'
}

@test "the session's own exit status passes through: 0, 1 and an interrupt's 130; others are mapped" {
    for code in 0 1 130; do
        FAKE_RUN_STATUS=$code adhoc
        [ "$status" -eq "$code" ]
    done
    FAKE_RUN_STATUS=2 adhoc
    [ "$status" -eq 70 ]
    FAKE_RUN_STATUS=137 adhoc
    [ "$status" -eq 70 ]
}

@test "the session's spill folder is its one writable mount, set as temp_directory, and is removed on exit" {
    adhoc
    [ "$status" -eq 0 ]
    spill=$(cat "$FAKE_SPILL")
    [[ "$spill" == "$DP_ADHOC_SPILL_DIR/test/adhoc-"* ]]
    grep -qx -- "$spill:$spill" "$FAKE_LOG"
    [ "$(grep -c -- '--volume' "$FAKE_LOG")" -eq 3 ]
    [ "$(grep -c ':ro$' "$FAKE_LOG")" -eq 2 ]
    grep -qx "SET temp_directory = '$spill'" "$FAKE_LOG"
    # Set before the configuration is locked.
    [ "$(grep -n "^SET temp_directory" "$FAKE_LOG" | cut -d: -f1)" -lt "$(grep -n "lock_configuration" "$FAKE_LOG" | cut -d: -f1)" ]
    [ ! -e "$spill" ]
}

@test "the spill folder is made over to the container's user, and a failed chown is exit 2" {
    adhoc
    [ "$status" -eq 0 ]
    [ "$(head -n 1 "$FAKE_CHOWN")" = "1000:1000 $(cat "$FAKE_SPILL")" ]

    rm -f "$FAKE_LOG"
    FAKE_CHOWN_STATUS=1 adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"cannot make the spill folder"* ]]
    [ ! -f "$FAKE_LOG" ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
}

@test "a spill folder that is not a mount point is refused with exit 2, and nothing is made" {
    FAKE_NOT_MOUNTED=1 adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_ADHOC_SPILL_DIR is not a mount point"* ]]
    [ ! -f "$FAKE_LOG" ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
    [ -z "$(ls "$DP_DATA_DIR/state/duckdb-tmp")" ]
}

@test "the environment's folder on the spill filesystem is made, owned by the run user, where it is missing" {
    rmdir "$DP_ADHOC_SPILL_DIR/test"
    adhoc
    [ "$status" -eq 0 ]
    [ "$(head -n 1 "$FAKE_CHOWN")" = "1000:1000 $DP_ADHOC_SPILL_DIR/test" ]
    [ -d "$DP_ADHOC_SPILL_DIR/test" ]
    [ "$(stat -c %a "$DP_ADHOC_SPILL_DIR/test")" = 700 ]
}

@test "nothing is written to the data folder's spill root" {
    adhoc
    [ "$status" -eq 0 ]
    [ -z "$(ls "$DP_DATA_DIR/state/duckdb-tmp")" ]
    run ! grep -qF "$DP_DATA_DIR/state/duckdb-tmp" "$FAKE_LOG"
}

@test "max_temp_directory_size is the filesystem's size less 1 GB, set before the configuration is locked" {
    FAKE_FS_BYTES=2876960768 adhoc
    [ "$status" -eq 0 ]
    grep -qx "SET max_temp_directory_size = '1876MB'" "$FAKE_LOG"
    grep -q -- "--output=size.*$DP_ADHOC_SPILL_DIR" "$FAKE_DF"
    [ "$(grep -n "max_temp_directory_size" "$FAKE_LOG" | cut -d: -f1)" -lt "$(grep -n "lock_configuration" "$FAKE_LOG" | cut -d: -f1)" ]
}

@test "a filesystem that cannot be sized, or is no bigger than the 1 GB kept, is refused with exit 2" {
    FAKE_FS_BYTES= adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"cannot read the size"* ]]
    FAKE_FS_BYTES=1000000000 adhoc
    [ "$status" -eq 2 ]
    [ ! -f "$FAKE_LOG" ]
}

@test "--memory-swap is the cap plus DP_CONTAINER_SWAP, in bytes" {
    DP_ADHOC_CONTAINER_MEMORY=1.5G DP_CONTAINER_SWAP=512m adhoc
    [ "$status" -eq 0 ]
    grep -x -A1 -- '--memory-swap' "$FAKE_LOG" | grep -qx "$((1610612736 + 536870912))"
    grep -x -A1 -- '--memory' "$FAKE_LOG" | grep -qx '1.5G'
}

@test "a missing DP_CONTAINER_SWAP, or one that is not a size, exits 2 with no container run" {
    run env -u DP_CONTAINER_SWAP "$BATS_TEST_DIRNAME/../dp-adhoc" < /dev/null
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_CONTAINER_SWAP is not set"* ]]
    DP_CONTAINER_SWAP="1g; rm" adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_CONTAINER_SWAP is not a size"* ]]
    DP_ADHOC_CONTAINER_MEMORY=lots adhoc
    [ "$status" -eq 2 ]
    [ ! -f "$FAKE_LOG" ]
}

@test "the spill folder is removed when the session fails too" {
    FAKE_RUN_STATUS=137 adhoc
    [ "$status" -eq 70 ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
}

@test "the session attaches a copy in its own spill folder, the shared copy untouched, and the copy is gone after exit" {
    before=$(find "$DP_DATA_DIR" | sort)
    adhoc
    [ "$status" -eq 0 ]
    spill=$(cat "$FAKE_SPILL")
    # The session had its own copy of the shared one, made over to its user.
    [ "$(cat "$FAKE_SESSION_COPY")" = "the single copy" ]
    grep -qx "1000:1000 $spill/catalog.sqlite" "$FAKE_CHOWN"
    # Nothing is left, and the shared copy is as it was.
    [ ! -e "$spill" ]
    [ "$(find "$DP_DATA_DIR" | sort)" = "$before" ]
    [ "$(cat "$DP_DATA_DIR/lake/adhoc/catalog.sqlite")" = "the single copy" ]
}

@test "the session's lock file is made over to the container's user, and a failed chown of it is exit 2" {
    adhoc
    [ "$status" -eq 0 ]
    grep -qx "1000:1000 $(cat "$FAKE_SPILL")/session.lock" "$FAKE_CHOWN"

    rm -f "$FAKE_LOG" "$FAKE_CHOWN"
    FAKE_CHOWN_FAIL_ON=2 adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"cannot make the session lock"* ]]
    [ ! -f "$FAKE_LOG" ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
}

@test "a failed chown of the catalog copy exits 2 with no container run and nothing left" {
    FAKE_CHOWN_FAIL_ON=3 adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"cannot make the catalog copy"* ]]
    [ ! -f "$FAKE_LOG" ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
}

@test "the session's lock is held while the container runs and gone with the folder after" {
    adhoc
    [ "$status" -eq 0 ]
    [ "$(cat "$FAKE_LOCK")" = "held" ]
    [ ! -e "$(cat "$FAKE_SPILL")" ]
}

@test "a failed copy of the catalog exits 2 naming the file, with no container run and nothing left" {
    FAKE_CP_STATUS=1 adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"cannot copy the lake's catalog $DP_DATA_DIR/lake/adhoc/catalog.sqlite"* ]]
    [ ! -f "$FAKE_LOG" ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
}

@test "the session's copy holds the shared copy as it was at start, though a new one is renamed over it after" {
    FAKE_RENAME_OVER="the next hour's copy" adhoc
    [ "$status" -eq 0 ]
    [ "$(cat "$FAKE_SESSION_COPY")" = "the single copy" ]
    [ "$(cat "$DP_DATA_DIR/lake/adhoc/catalog.sqlite")" = "the next hour's copy" ]
}

@test "a session's failure leaves nothing behind either" {
    FAKE_RUN_STATUS=137 adhoc
    [ "$status" -eq 70 ]
}

@test "no copy yet exits 2 and says so, with no container run" {
    rm "$DP_DATA_DIR/lake/adhoc/catalog.sqlite"
    adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"no copy of the lake's catalog yet"* ]]
    [ ! -f "$FAKE_LOG" ]
}

@test "a missing data folder exits 2 and says so" {
    rmdir "$DP_DATA_DIR/lake/data"
    adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"data folder is not there"* ]]
}

@test "a setting missing or malformed exits 2" {
    for variable in DP_ENV_FILE DP_RUN_USER DP_ADHOC_CONTAINER_MEMORY DP_DATA_DIR \
        DP_CONTAINER_SWAP DP_ADHOC_SPILL_DIR DP_ADHOC_MEMORY_LIMIT DP_ADHOC_THREADS; do
        run env -u "$variable" "$BATS_TEST_DIRNAME/../dp-adhoc" < /dev/null
        [ "$status" -eq 2 ]
        [[ "$output" == *"$variable is not set"* ]]
    done
    DP_ADHOC_THREADS=0 adhoc
    [ "$status" -eq 2 ]
    DP_ADHOC_MEMORY_LIMIT="4GB'; DROP" adhoc
    [ "$status" -eq 2 ]
    DP_ENV_FILE="/etc/dp/bad name.env" adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_ENV_FILE is not <environment>.env"* ]]
}

@test "an unreachable daemon exits 75 and docker's 125 is 2" {
    FAKE_INFO_STATUS=1 adhoc
    [ "$status" -eq 75 ]
    FAKE_RUN_STATUS=125 adhoc
    [ "$status" -eq 2 ]
}

@test "an argument or an unknown option exits 64, and --help exits 0" {
    adhoc extra
    [ "$status" -eq 64 ]
    adhoc --nope
    [ "$status" -eq 64 ]
    adhoc --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"read-only"* ]]
}

@test "the launcher does not nice the docker client, which bounds nothing" {
    ! grep -n "nice" "$BATS_TEST_DIRNAME/../dp-adhoc" | grep -v '^[0-9]*:#'
}

@test "the launcher takes no VM-wide lock, only a shared one on its own session file" {
    ! grep -n "DP_LOCK_FILE\|dp.lock\|flock -x" "$BATS_TEST_DIRNAME/../dp-adhoc" | grep -v '^[0-9]*:#'
    grep -q 'flock -s 9' "$BATS_TEST_DIRNAME/../dp-adhoc"
}

@test "the session runs the image current.env names, whatever TURPIN_IMAGE_DP or DP_IMAGE say" {
    TURPIN_IMAGE_DP=registry/dark-portal@sha256:hook DP_IMAGE=dp:old adhoc
    [ "$status" -eq 0 ]
    grep -qx -- 'registry/dark-portal@sha256:current' "$FAKE_LOG"
    ! grep -q -- 'sha256:hook\|dp:old' "$FAKE_LOG"
}

@test "a DP_IMAGE in the environment or the .env is ignored with a warning, and none is no warning" {
    DP_IMAGE=dp:old adhoc
    [ "$status" -eq 0 ]
    [[ "$output" == *"DP_IMAGE is ignored"* ]]
    echo "DP_IMAGE=dp:old" > "$DP_ENV_FILE"
    adhoc
    [ "$status" -eq 0 ]
    [[ "$output" == *"DP_IMAGE is ignored"* ]]
    echo "DP_DATA_DIR=x" > "$DP_ENV_FILE"
    adhoc
    [[ "$output" != *"DP_IMAGE"* ]]
}

@test "it reads no state: a changing host does not stop a session, and no run folder is mounted" {
    for state in "changing: deploy 7" "none" "failed: the restore did not complete"; do
        echo "$state" > "$TURPIN_RUN_DIR/dark-portal/test/state"
        adhoc
        [ "$status" -eq 0 ] || { echo "$state: $status"; return 1; }
    done
    rm "$TURPIN_RUN_DIR/dark-portal/test/state"
    adhoc
    [ "$status" -eq 0 ]
    ! grep -q "turpin-run" "$FAKE_LOG"
}

@test "no current.env, or one with no image line, exits 2 with no image yet and no container" {
    rm "$TURPIN_RUN_DIR/dark-portal/test/current.env"
    adhoc
    [ "$status" -eq 2 ]
    [[ "$output" == *"no image yet"* ]]
    echo "OTHER=1" > "$TURPIN_RUN_DIR/dark-portal/test/current.env"
    adhoc
    [ "$status" -eq 2 ]
    [ ! -f "$FAKE_LOG" ]
    [ -z "$(ls "$DP_ADHOC_SPILL_DIR/test")" ]
}
