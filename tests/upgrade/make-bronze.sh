#!/usr/bin/env bash
# Makes made-up bronze snapshots, the same for every engine compared:
#
#   make-bronze.sh DUCKDB DATA_DIR FIRST_HOUR HOURS LISTINGS [FROM]
#
# DUCKDB is a DuckDB shell, DATA_DIR a data folder of `dp`'s (docs/5.4.1),
# FIRST_HOUR the first hour as 2026-12-20T00, HOURS how many hours the whole
# series has and LISTINGS how many listings an hour holds, a multiple of 1,000.
# FROM is the first hour of the series to write, 0 where it is not given, so
# that a series can be written in two parts. Everything comes from
# arithmetic on the hour and the listing's number, so a rerun writes the same
# rows. The listings are made to meet each rule of docs/5.2.2: some leave, some
# are bought in part, some are missing for an hour, their time left runs down,
# many share a price, and hour 17 of the series has no file (a gap).
#
# Exits 0 when the files are written, 64 on a usage error, 1 where DuckDB fails.
set -euo pipefail
number='^(0|[1-9][0-9]*)$'
if (($# < 5 || $# > 6)) || [[ ! "$3" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}$ ]] ||
    ! date -d "${3/T/ }:00:00 UTC" > /dev/null 2>&1 ||
    [[ ! "$4" =~ $number || ! "$5" =~ ^[1-9][0-9]*000$ || ! "${6:-0}" =~ $number ]]; then
    sed -n '2,/^set /p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//' >&2
    exit 64
fi
duckdb=$1 data=$2 first=$3 hours=$4 listings=$5 from=${6:-0}
bronze="$data/bronze/commodities/eu"
mkdir -p "$bronze"
churn=$((listings / 20))
for ((k = from; k < hours; k++)); do
    ((k == 17)) && continue
    start=$(date -u -d "${first/T/ }:00:00 UTC + $k hours" '+%Y-%m-%d %H:00:00+00')
    file="$bronze/$(date -u -d "$start" '+%Y-%m-%dT%H').parquet"
    # A listing is number j, posted in hour (j - LISTINGS) / churn + 1 or, below
    # LISTINGS, before the series; it is up until its life, 12 to 48 hours or
    # sold sooner, has run. A tenth of the units sell each hour for one in seven.
    "$duckdb" -batch -init /dev/null -c "
COPY (
    WITH numbered AS (
        SELECT j,
            CASE WHEN j < $listings THEN -(j % 40) ELSE (j - $listings) // $churn + 1 END AS posted,
            1 + (j * 31) % 47 AS life,
            1 + (j * 13) % 200 AS units,
            100 + (j * 2654435761) % 4294967296 % 400 AS item
        FROM range(0, $listings + $k * $churn) t(j)
    ), up AS (
        SELECT *, $k - posted AS age FROM numbered WHERE posted <= $k AND posted + life > $k
            AND NOT (j % 50 = 0 AND $k - posted = 3)
    )
    SELECT TIMESTAMPTZ '$start' AS hour,
        TIMESTAMPTZ '$start' + INTERVAL 31 MINUTE AS last_modified,
        TIMESTAMPTZ '$start' + INTERVAL 32 MINUTE AS fetched_at,
        CAST(1000000000 + j AS UBIGINT) AS id,
        CAST(item AS UINTEGER) AS item,
        CAST(greatest(1, units - CASE WHEN j % 7 = 0 THEN age * (units // 10) ELSE 0 END) AS UINTEGER) AS quantity,
        CAST(100 * (100 + item % 97 + (j * 7919) % 60 - posted % 5) AS UBIGINT) AS unit_price,
        CASE WHEN life - age <= 1 THEN 'SHORT' WHEN life - age <= 2 THEN 'MEDIUM'
            WHEN life - age <= 12 THEN 'LONG' ELSE 'VERY_LONG' END AS time_left
    FROM up ORDER BY id
) TO '$file' (FORMAT PARQUET);" > /dev/null || exit 1
done
