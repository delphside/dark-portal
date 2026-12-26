#!/usr/bin/env bash
# Compares two of `dp`'s lakes row by row, each read by its own DuckDB:
#
#   compare-lakes.sh OLD_DUCKDB OLD_DATA_DIR NEW_DUCKDB NEW_DATA_DIR WORK_DIR \
#       [gold]
#
# The regression test of a DuckDB upgrade: the old engine's lake and the new
# one's, over the same bronze, must hold the same rows. Each shell opens its own
# lake's catalog read-only, writes every table of `meta`, `silver`, `gold` and
# `reference` to Parquet under WORK_DIR, which must not exist yet, and the new
# shell compares the columns, their types and the rows, duplicates counted. The
# columns that hold when a run happened are left out: they differ between any
# two runs. The shells need the extensions `ducklake` and `sqlite` installed.
#
# With `gold` it compares only `gold.item_hour` and `gold.price_level_hour`, from
# the later of the two lakes' first hours to the earlier of their last, for lakes
# that have since collected or expired different hours. An hour inside that span
# that one lake lacks is a difference; it prints each lake's first and last
# hour, which are the reader's to check, as a lake that lost its oldest or newest
# hours only shortens the span.
#
# It reads the catalogs without `dp`'s lock, and a job cannot commit while one is
# being read: run it on a lake in use only between the jobs' runs.
#
# Exits 0 where every table is the same, 1 where one differs, naming it, 64 on a
# usage error and 2 where a lake could not be read.
set -euo pipefail
if (($# < 5 || $# > 6)) || [[ "${6:-gold}" != gold ]]; then
    sed -n '2,/^set /p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//' >&2
    exit 64
fi
old_shell=$1 new_shell=$3 work=$5

# An absolute path, because the attach names the data folder itself: a copied or
# moved lake's catalog still holds the folder it was made in.
old=$(realpath -e "$2") || exit 2
new=$(realpath -e "$4") || exit 2
mkdir "$work" || exit 2

# A 2.0 shell that finds a coding agent running it writes for the agent.
export DUCKDB_AGENT_MODE=0

# Columns whose value is the run's own time.
run_times="'applied_at', 'committed_at', 'found_at', 'closed_at', 'warned_at', 'recorded_at'"

in_lake() {
    local shell=$1 data=$2
    shift 2
    "$shell" -batch -init /dev/null -csv -noheader \
        -c "LOAD ducklake; LOAD sqlite; ATTACH 'ducklake:sqlite:$data/lake/catalog.sqlite' AS lake
            (READ_ONLY, DATA_PATH '$data/lake/data/', OVERRIDE_DATA_PATH true); USE lake;" \
        "$@"
}
tables() {
    in_lake "$1" "$2" -c "SELECT table_schema || '.' || table_name FROM information_schema.tables
        WHERE table_catalog = 'lake' AND table_schema IN ('meta', 'silver', 'gold', 'reference') ORDER BY 1"
}
columns() {
    in_lake "$1" "$2" -c "SELECT column_name || ' ' || data_type FROM information_schema.columns
        WHERE table_catalog = 'lake' AND table_schema || '.' || table_name = '$3'
        AND column_name NOT IN ($run_times) ORDER BY ordinal_position"
}
write() {
    local list
    list=$(in_lake "$1" "$2" -c "SELECT string_agg('\"' || column_name || '\"', ', ' ORDER BY ordinal_position)
        FROM information_schema.columns WHERE table_catalog = 'lake'
        AND table_schema || '.' || table_name = '$3' AND column_name NOT IN ($run_times)")
    list=${list#\"} list=${list%\"}
    in_lake "$1" "$2" -c "COPY (SELECT ${list//\"\"/\"} FROM $3 $span) TO '$4' (FORMAT PARQUET)" > /dev/null
}

old_tables=$(tables "$old_shell" "$old") || exit 2
new_tables=$(tables "$new_shell" "$new") || exit 2
if [[ -z "$old_tables" || "$old_tables" != "$new_tables" ]]; then
    printf 'the tables differ:\n%s\n--\n%s\n' "$old_tables" "$new_tables"
    exit 1
fi

# The rows compared: all, or with `gold` those of the span both lakes hold.
span=""
if (($# == 6)); then
    old_tables=$'gold.item_hour\ngold.price_level_hour'
    ends="SELECT epoch_ms(min(hour)), epoch_ms(max(hour)) FROM gold.item_hour"
    old_ends=$(in_lake "$old_shell" "$old" -c "$ends") || exit 2
    new_ends=$(in_lake "$new_shell" "$new" -c "$ends") || exit 2
    if [[ ! "$old_ends,$new_ends" =~ ^([0-9]+),([0-9]+),([0-9]+),([0-9]+)$ ]]; then
        echo "a lake holds no hour of gold" >&2
        exit 2
    fi
    from=$((BASH_REMATCH[1] > BASH_REMATCH[3] ? BASH_REMATCH[1] : BASH_REMATCH[3]))
    until=$((BASH_REMATCH[2] < BASH_REMATCH[4] ? BASH_REMATCH[2] : BASH_REMATCH[4]))
    if ((from > until)); then
        echo "the lakes hold no hour in common" >&2
        exit 2
    fi
    hours() { echo "$(date -u -d "@$(($1 / 1000))" +%FT%H) to $(date -u -d "@$(($2 / 1000))" +%FT%H) UTC"; }
    echo "old lake: $(hours "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}")"
    echo "new lake: $(hours "${BASH_REMATCH[3]}" "${BASH_REMATCH[4]}")"
    echo "compared: $(hours "$from" "$until")"
    span="WHERE epoch_ms(hour) BETWEEN $from AND $until"
fi

status=0
while IFS= read -r table; do
    old_columns=$(columns "$old_shell" "$old" "$table") || exit 2
    new_columns=$(columns "$new_shell" "$new" "$table") || exit 2
    if [[ "$old_columns" != "$new_columns" ]]; then
        printf '%s: DIFFERENT COLUMNS\n%s\n--\n%s\n' "$table" "$old_columns" "$new_columns"
        status=1
        continue
    fi
    write "$old_shell" "$old" "$table" "$work/$table.old.parquet" || exit 2
    write "$new_shell" "$new" "$table" "$work/$table.new.parquet" || exit 2
    result=$("$new_shell" -batch -init /dev/null -csv -noheader -c "
        SELECT (SELECT count(*) FROM '$work/$table.old.parquet'),
            (SELECT count(*) FROM (FROM '$work/$table.old.parquet' EXCEPT ALL FROM '$work/$table.new.parquet')),
            (SELECT count(*) FROM (FROM '$work/$table.new.parquet' EXCEPT ALL FROM '$work/$table.old.parquet'))") || exit 2
    IFS=, read -r rows only_old only_new <<< "$result"
    if ((only_old == 0 && only_new == 0)); then
        echo "$table: same, $rows rows"
    else
        echo "$table: DIFFERENT, $rows rows in the old; $only_old only in the old, $only_new only in the new"
        status=1
    fi
done <<< "$old_tables"
exit "$status"
