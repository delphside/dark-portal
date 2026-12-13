-- The moves of Blizzard's refresh schedule (docs/5.4.2-storage-schema.md,
-- `reference`): `dp transform` records the first hour of each run of hours
-- refreshed further than the tolerance from the usual refresh time (`moved`),
-- and the first hour back within it (`ended`), in the hour's own transaction.
-- Bronze's `last_modified` stays the raw history. Only what DuckLake
-- supports: no key.

-- Key: market, hour. `kind` is `moved` or `ended`. The seconds are past the
-- hour, 0 to 3599.
CREATE TABLE reference.refresh_move (
    market VARCHAR NOT NULL,
    hour TIMESTAMPTZ NOT NULL,
    kind VARCHAR NOT NULL,
    refresh_past_hour_seconds USMALLINT NOT NULL,
    usual_refresh_past_hour_seconds USMALLINT NOT NULL,
    hours_learned_from USMALLINT NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL
);
