#!/usr/bin/env bash
# Compares a lake's newest gold hours with the export files `dp` wrote for them:
#
#   compare-export.sh DUCKDB DATA_DIR [HOURS]
#
# The go or no-go check of a DuckDB upgrade: straight after the deploy, before
# the next hourly run, the export files are the old engine's, and the new
# engine's reading of `gold.item_hour` and `gold.price_level_hour` must give the
# same rows. It compares the newest HOURS hours the lake or the files hold (24
# unless given), so an hour missing from either is a difference, and only reads.
# The shell needs the extensions `ducklake` and `sqlite`.
#
# Exits 0 where every hour is the same, 1 where a table differs, naming it, 64
# on a usage error and 2 where the lake or a file could not be read.
set -euo pipefail
if (($# < 2 || $# > 3)) || [[ ! "${3:-24}" =~ ^[1-9][0-9]*$ ]]; then
    sed -n '2,/^set /p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//' >&2
    exit 64
fi
duckdb=$1 hours=${3:-24}

# An absolute path, because the attach names the data folder itself: a copied or
# moved lake's catalog still holds the folder it was made in.
data=$(realpath -e "$2") || exit 2

# A 2.0 shell that finds a coding agent running it writes for the agent.
export DUCKDB_AGENT_MODE=0

status=0
for table in item_hour price_level_hour; do
    result=$("$duckdb" -batch -init /dev/null -csv -noheader -c "
        LOAD ducklake; LOAD sqlite;
        ATTACH 'ducklake:sqlite:$data/lake/catalog.sqlite' AS lake
            (READ_ONLY, DATA_PATH '$data/lake/data/', OVERRIDE_DATA_PATH true);
        CREATE TEMP TABLE newest AS
            (SELECT hour FROM lake.gold.$table
             UNION SELECT hour FROM read_parquet('$data/export/$table/*.parquet'))
            ORDER BY hour DESC LIMIT $hours;
        CREATE TEMP TABLE lake_rows AS
            FROM lake.gold.$table WHERE hour IN (FROM newest);
        CREATE TEMP TABLE file_rows AS
            FROM read_parquet('$data/export/$table/*.parquet') WHERE hour IN (FROM newest);
        SELECT (SELECT count(*) FROM newest), (SELECT count(*) FROM lake_rows),
            (SELECT count(*) FROM (FROM lake_rows EXCEPT ALL FROM file_rows)),
            (SELECT count(*) FROM (FROM file_rows EXCEPT ALL FROM lake_rows))") || exit 2
    IFS=, read -r held rows only_lake only_files <<< "$result"
    if ((held == 0)); then
        echo "neither the lake nor the files hold an hour of $table" >&2
        exit 2
    fi
    if ((only_lake == 0 && only_files == 0)); then
        echo "$table: same, $rows rows in $held hours"
    else
        echo "$table: DIFFERENT, $rows rows in $held hours; $only_lake only in the lake, $only_files only in the files"
        status=1
    fi
done
exit "$status"
