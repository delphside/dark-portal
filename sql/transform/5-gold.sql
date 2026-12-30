-- Step 5 of an hour: the hour's gold rows
-- (docs/5.2.3-consumable-profiles.md, docs/5.4.2-storage-schema.md, `gold`).
-- Runs inside the hour's one transaction, after silver's steps and before
-- `meta`, so gold holds exactly the hours that are processed.
--
-- Prices and depth come from the hour's live listings, `next_live`, which are
-- exactly the snapshot's listings less any that reappeared; the flows come
-- from the hour's events. The first hour collected writes no events, so its
-- flows are null, not 0. The default N and the fill price are the measures of
-- sql/profiles.sql, whose macros hold the arithmetic; they are worked out here
-- from the hour's own rows, before those are in gold, and the default N also
-- from the sold estimates gold holds for the earlier hours of its window.
--
-- Reads:   next_live, marked (the live listings of the hour before),
--          hour_event, current_hour, the vocabulary (kind_*()), held_hour,
--          gold.item_hour (earlier hours), default_n_window_hours(), default_n_of,
--          units_taken and fill_of.
-- Makes:   hour_level, hour_flow, hour_item, hour_default_n, hour_fill.

-- Each distinct price an item lists, with the units and listings at it, and
-- the units at or below it.
CREATE OR REPLACE TEMP TABLE hour_level AS
SELECT item, unit_price, sum(quantity) AS units, count(*) AS listings,
       sum(sum(quantity)) OVER (PARTITION BY item ORDER BY unit_price) AS up_to
FROM next_live
GROUP BY item, unit_price;

INSERT INTO gold.price_level_hour (item, hour, unit_price, units, listings)
SELECT l.item, c.hour, l.unit_price, CAST(l.units AS UINTEGER), CAST(l.listings AS UINTEGER)
FROM hour_level l CROSS JOIN current_hour c
ORDER BY l.item, l.unit_price;

-- Each item's flows in the hour, in units. The sold estimate is the floor,
-- the units of partial sales, plus the units of listings gone from the front,
-- so the floor is never above it.
CREATE OR REPLACE TEMP TABLE hour_flow AS
SELECT
    item,
    sum(units) FILTER (WHERE kind = kind_posted()) AS posted_units,
    sum(units) FILTER (WHERE kind = kind_partly_sold()) AS sold_floor_units,
    sum(units) FILTER (WHERE kind IN (kind_partly_sold(), kind_sold())) AS sold_estimate_units,
    sum(units) FILTER (WHERE kind = kind_expired()) AS expired_units,
    sum(units) FILTER (WHERE kind = kind_cancelled()) AS cancelled_units
FROM hour_event
GROUP BY item;

-- A row for every item listed now or listed the hour before: an item that
-- sold out has a row with no lowest price and its flows, and the hour after
-- that, with nothing listed either time, has none.
CREATE OR REPLACE TEMP TABLE hour_item AS
WITH listed AS (
    SELECT item, min(unit_price) AS lowest, sum(quantity) AS units_listed, count(*) AS listings
    FROM next_live
    GROUP BY item
),
items AS (
    SELECT item FROM next_live
    UNION
    SELECT item FROM marked
)
SELECT
    i.item, c.hour, l.lowest,
    CAST(coalesce(l.units_listed, 0) AS UBIGINT) AS units_listed,
    CAST(coalesce(l.listings, 0) AS UINTEGER) AS listings,
    CASE WHEN c.span IS NOT NULL THEN CAST(coalesce(f.posted_units, 0) AS UBIGINT) END AS posted_units,
    CASE WHEN c.span IS NOT NULL THEN CAST(coalesce(f.sold_floor_units, 0) AS UBIGINT) END AS sold_floor_units,
    CASE WHEN c.span IS NOT NULL THEN CAST(coalesce(f.sold_estimate_units, 0) AS UBIGINT) END AS sold_estimate_units,
    CASE WHEN c.span IS NOT NULL THEN CAST(coalesce(f.expired_units, 0) AS UBIGINT) END AS expired_units,
    CASE WHEN c.span IS NOT NULL THEN CAST(coalesce(f.cancelled_units, 0) AS UBIGINT) END AS cancelled_units,
    CAST(c.span AS USMALLINT) AS span
FROM items i
CROSS JOIN current_hour c
LEFT JOIN listed l ON l.item = i.item
LEFT JOIN hour_flow f ON f.item = i.item;

-- Each item's default N at the hour, as default_n gives it once the hour is in
-- gold: over the hours held before this one in the window, and this one, each
-- with a span of 1.
CREATE OR REPLACE TEMP TABLE hour_default_n AS
WITH counted AS (
    SELECT held.hour
    FROM held_hour held CROSS JOIN current_hour c
    WHERE held.hour_no BETWEEN c.hour_number - default_n_window_hours() + 1
                           AND c.hour_number - 1
      AND held.span = 1
),
sales AS (
    SELECT i.item, coalesce(before.sold_estimate_units, 0) AS sold
    FROM hour_item i
    CROSS JOIN counted
    LEFT JOIN gold.item_hour before ON before.item = i.item AND before.hour = counted.hour
    UNION ALL
    SELECT item, sold_estimate_units FROM hour_item WHERE span = 1
)
SELECT i.item, default_n_of(s.sold) AS default_n
FROM hour_item i
LEFT JOIN sales s ON s.item = i.item
GROUP BY i.item;

-- Each listed item's fill price at its default N, as fill_price gives it once
-- the hour is in gold.
CREATE OR REPLACE TEMP TABLE hour_fill AS
SELECT item, fill_of(sum(CAST(unit_price AS HUGEINT) * taken), sum(taken)) AS fill
FROM (
    SELECT l.item, l.unit_price, units_taken(l.units, l.up_to, d.default_n) AS taken
    FROM hour_level l
    JOIN hour_default_n d ON d.item = l.item
)
GROUP BY item;

INSERT INTO gold.item_hour (
    item, hour, lowest, units_listed, listings, posted_units, sold_floor_units,
    sold_estimate_units, expired_units, cancelled_units, span, default_n, fill_price,
    fill_units)
SELECT
    i.item, i.hour, i.lowest, i.units_listed, i.listings, i.posted_units, i.sold_floor_units,
    i.sold_estimate_units, i.expired_units, i.cancelled_units, i.span, d.default_n,
    struct_extract(f.fill, 'price'), struct_extract(f.fill, 'units')
FROM hour_item i
JOIN hour_default_n d ON d.item = i.item
LEFT JOIN hour_fill f ON f.item = i.item
ORDER BY i.item;
