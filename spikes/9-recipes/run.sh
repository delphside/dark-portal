#!/bin/bash
# The recipe spike of #9, run on the non-production VM: what Blizzard's recipe,
# modified-crafting and item responses hold, and whether a recipe with no
# crafted item can be joined to its items by name. Reads only: Blizzard's API
# with E5's client, and E5's bronze item files. Writes to a new folder under
# ~/recipe-spike, report.md last. Takes about 15 minutes.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ENV_FILE=${DP_ENV_FILE:-/etc/dp/e5.env}
DUCKDB=${DUCKDB:-$HOME/sizing-data/bin/duckdb}
OUT=$HOME/recipe-spike/$(date -u +%Y%m%dT%H%M%S)
[ -x "$DUCKDB" ] || { echo "no DuckDB at $DUCKDB: set DUCKDB" >&2; exit 1; }
mkdir -p "$OUT"

setting() { sudo sed -n "s/^$1=//p" "$ENV_FILE" | tr -d "\r\"'"; }
data=$(setting DP_DATA_DIR)
id=$(setting DP_BLIZZARD_CLIENT_ID)
secret_file=$(setting DP_BLIZZARD_CLIENT_SECRET_FILE)

sudo "$DUCKDB" -c "COPY (
  SELECT item, body FROM read_parquet('$data/bronze/items/*.parquet')
  WHERE status = 200
  QUALIFY row_number() OVER (PARTITION BY item ORDER BY fetched_at DESC) = 1
) TO '/dev/stdout' (FORMAT json)" >"$OUT/items.jsonl"

# The secret reaches the script on its standard input, never on a command line.
sudo cat "$secret_file" | python3 -I "$HERE/recipes.py" "$id" "$OUT"
echo "report: $OUT/report.md"
