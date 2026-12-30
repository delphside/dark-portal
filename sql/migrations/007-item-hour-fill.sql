-- The fill price of each hour (docs/5.4.2-storage-schema.md, `gold`): the
-- default N at the hour, the fill price at it and the units it covers, which
-- the hour's transform writes. Null for every hour held before this migration,
-- which nothing fills afterwards: such an hour leaves with the hourly keep.

ALTER TABLE gold.item_hour ADD COLUMN default_n UINTEGER;
ALTER TABLE gold.item_hour ADD COLUMN fill_price DECIMAL(18, 2);
ALTER TABLE gold.item_hour ADD COLUMN fill_units UBIGINT;
