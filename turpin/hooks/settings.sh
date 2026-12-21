# shellcheck shell=bash
# shellcheck disable=SC2034 # what a hook that sources this file reads
# The deploy hooks' settings, each a constant here (docs/5.4.1 *Deploy hook
# settings*). An environment variable of the same name overrides it, for tests
# only.
# Sourced by common.sh; it is not a hook, and Turpin carries it with them.

# The deploy window, in minutes of the hour in UTC, both included: 40 to 59 and
# 0 to 10. Chosen: after an hourly run's processing and 25 minutes before the
# next start.
: "${DP_DEPLOY_WINDOW_START:=40}"
: "${DP_DEPLOY_WINDOW_END:=10}"

# How long a hook waits for the VM-wide lock, in seconds: `LOCK_WAIT` of
# src/settings/scheduling.rs, which a bats test checks it equals.
: "${DP_LOCK_WAIT:=600}"

# How long post-deploy waits for the first hourly run after the deploy, in
# seconds: from the window's first minute to the next hourly start, 55 minutes,
# and the hourly run time limit, 55 minutes.
: "${DP_POST_DEPLOY_WAIT:=6600}"
# The seconds between its reads of the unit.
: "${DP_POST_DEPLOY_POLL:=30}"

# Where a host keeps each environment's `.env` (docs/5.3.2 *What a host holds*),
# and Turpin's folder of run folders (design §11 *The run folder*).
: "${DP_ENV_DIR:=/etc/dp}"
: "${TURPIN_RUN_DIR:=/var/lib/turpin-run}"

# The names above that a `.env` never sets.
HOOK_SETTINGS=(DP_DEPLOY_WINDOW_START DP_DEPLOY_WINDOW_END DP_LOCK_WAIT
    DP_POST_DEPLOY_WAIT DP_POST_DEPLOY_POLL DP_ENV_DIR)
