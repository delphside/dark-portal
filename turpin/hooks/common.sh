# shellcheck shell=bash
# shellcheck disable=SC2034 # what a hook that sources this file reads
# What the deploy hooks share (docs/5.3.7 *What each hook does*): their exits,
# the environment's `.env`, the VM-wide lock, the `dp-run` of the deploy's
# payload and the container that reaches the data folder. Sourced by each hook;
# it is not one. Each hook sets `set -euo pipefail` itself.

hook_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=settings.sh
. "$hook_dir/settings.sh"
hook_name=$(basename "$0")

# The catalog, under the data folder (docs/5.4.2 *The lake*); one place for it.
CATALOG_PATH='lake/catalog.sqlite'

# What a hook reads in the record `dp migrate --record` writes: `applied`, what
# it applied (present only once it has finished: the migration versions, `[]`
# only where the catalog is unchanged, `["catalog-format"]` where no migration
# was applied but the catalog changed), and `checksum`, the catalog's checksum
# after.
MIGRATION_APPLIED='.applied'
MIGRATION_CHECKSUM='.checksum'

die() {
    local status=$1
    shift
    echo "$hook_name: $*" >&2
    exit "$status"
}

# The status a missing or unreadable `.env`, lock file or setting ends a hook
# with: 2, the fundamental error, unless the hook says otherwise.
env_fault_status=2

# need NAME...: each variable is set and not empty.
need() {
    local name
    for name in "$@"; do
        if [[ -z "${!name:-}" ]]; then
            die "$env_fault_status" "$name is not set"
        fi
    done
}

# load_env: reads the environment's `.env`, which holds no secret, into the
# environment as its DP_* variables, and names its path in `env_file`. The
# hooks' own settings are never taken from it.
load_env() {
    need TURPIN_ENV
    if [[ ! "$TURPIN_ENV" =~ ^[a-z0-9][a-z0-9-]*$ ]]; then
        die "$env_fault_status" "TURPIN_ENV is not an environment's name: $TURPIN_ENV"
    fi
    env_file="$DP_ENV_DIR/$TURPIN_ENV.env"
    if [[ ! -r "$env_file" ]]; then
        die "$env_fault_status" "the environment's .env is missing or unreadable: $env_file"
    fi
    local line name setting skip
    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ "$line" =~ ^(DP_[A-Za-z0-9_]*)=(.*)$ ]] || continue
        name=${BASH_REMATCH[1]}
        skip=false
        for setting in "${HOOK_SETTINGS[@]}"; do
            if [[ "$name" == "$setting" ]]; then
                skip=true
            fi
        done
        if [[ "$skip" == false ]]; then
            export "$name=${BASH_REMATCH[2]}"
        fi
    done < "$env_file"
}

# open_lock: the VM-wide lock's file, opened for reading on descriptor 9, as
# flock needs and the deploy user may.
open_lock() {
    need DP_LOCK_FILE
    if [[ ! -r "$DP_LOCK_FILE" ]]; then
        die "$env_fault_status" "the lock file is missing or unreadable: $DP_LOCK_FILE"
    fi
    exec 9< "$DP_LOCK_FILE"
}

# take_lock: the VM-wide lock, held until the hook ends, waiting the lock wait.
# Returns non-zero where that ran out.
take_lock() {
    open_lock
    flock -w "$DP_LOCK_WAIT" 9
}

# the_deploy: the variables a hook of a deploy is given (design §8).
the_deploy() {
    need TURPIN_ENV TURPIN_DEPLOY TURPIN_DEPLOY_DIR TURPIN_IMAGE_DP
    if [[ ! -d "$TURPIN_DEPLOY_DIR" ]]; then
        die 2 "the deploy's folder is not there: $TURPIN_DEPLOY_DIR"
    fi
}

# dp_run SUBCOMMAND [ARGUMENT...]: the `dp-run` in the deploy's payload, on the
# image TURPIN_IMAGE_DP names, which makes no state check. The lock's
# descriptor is not passed on.
dp_run() {
    local script="$TURPIN_DEPLOY_DIR/payload/host_files/deploy/dp-run"
    if [[ ! -x "$script" ]]; then
        die 2 "the payload has no dp-run: $script"
    fi
    DP_ENV_FILE="$env_file" TURPIN_IMAGE_DP="$TURPIN_IMAGE_DP" "$script" "$@" 9>&-
}

# in_image MOUNT... -- SCRIPT [ARGUMENT...]: runs SCRIPT with `sh` in the image
# as root, which the data folder's owner and the deploy user's folder need. It
# has no network and only the capabilities to read and own those files, and
# runs in `dp.slice` with the jobs and the sessions (docs/5.3.4 *Memory*). Each
# MOUNT is `source` or `source:ro`, bound at its own path; a source that is
# missing is an error, never a folder docker makes. The lock's descriptor is
# not passed on.
in_image() {
    local mounts=() mount
    while [[ "$1" != -- ]]; do
        mount=$1
        if [[ "$mount" == *:ro ]]; then
            mounts+=(--mount "type=bind,source=${mount%:ro},target=${mount%:ro},readonly")
        else
            mounts+=(--mount "type=bind,source=$mount,target=$mount")
        fi
        shift
    done
    shift
    local script=$1
    shift
    docker run --rm --init --user 0:0 --network none --read-only \
        --cgroup-parent dp.slice --cap-drop ALL --cap-add CHOWN --cap-add DAC_OVERRIDE --cap-add FOWNER \
        --security-opt no-new-privileges "${mounts[@]}" \
        --entrypoint /bin/sh "$TURPIN_IMAGE_DP" -c "$script" sh "$@" 9>&-
}

# copy_over_script: what `in_image` runs to copy a file into the deploy's
# folder and make it over to the deploy user: SOURCE DESTINATION UID GID.
# shellcheck disable=SC2016 # the script is the container's, not this shell's
COPY_OUT_SCRIPT='set -eu
cp "$1" "$2.partial"
chown "$3:$4" "$2.partial"
chmod 0600 "$2.partial"
sync "$2.partial"
mv -f "$2.partial" "$2"'
