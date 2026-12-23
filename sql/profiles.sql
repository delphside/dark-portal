-- The measures of docs/5.2.3-consumable-profiles.md and
-- docs/5.2.4-opportunity-screen.md, defined once, over the names of the gold
-- and reference tables: gold.price_level_hour,
-- gold.item_hour, gold.item_day and reference.item. `dp` loads this over the
-- lake; a client loads it from the export, whose profiles.sql first names
-- those tables over its Parquet files (docs/5.4.2-storage-schema.md, *Views
-- and macros*).
--
-- Everything is TEMP, so it lives in the loading session whatever catalog is
-- default, and nothing is written to the lake.
--
-- It needs macros that come before it, one for each setting it reads, from
-- `dp`'s settings modules, so that no setting is written twice
-- (docs/5.4.1-configuration.md, *Profiles* and *Screen*): the profile's
-- default_n_window_hours(), turnover_window_hours() and
-- depth_ladder_cutoff_hours(), and the screen's usual_price_window_hours(),
-- least_usual_price_hours(), auction_cut(), least_margin(),
-- least_gold_per_hour() and lasting_dip_share().
--
-- No ICU function is used: an hour is compared by its number, from epoch_ms
-- (docs/5.1.3-technology-decisions.md, *time arithmetic*). A macro's
-- parameters are named so that none is also a column of a table the macro
-- reads, and the tables inside a macro take aliases (`held`, `hist`, `lvl` and so on)
-- that a caller's own would not, since a caller's argument such as `i.item`
-- is read where the macro's tables are in scope.

-- The hours since the epoch of an hour: the one place in this file that an hour
-- becomes a number.
CREATE OR REPLACE TEMP MACRO hour_number(x) AS CAST(epoch_ms(x) // 3600000 AS BIGINT);

-- The hours held, as gold shows them: an hour any item has a row for. A
-- median or a mean of hourly flows counts the hours held with a span of 1,
-- and an item with no row in one of them sold nothing in it.
CREATE OR REPLACE TEMP VIEW held_hour AS
SELECT hour, hour_number(hour) AS hour_no, min(span) AS span
FROM gold.item_hour
GROUP BY hour;

-- The latest hour held.
CREATE OR REPLACE TEMP MACRO latest_hour() AS (SELECT max(hour) FROM gold.item_hour);

-- Whether an hour is in the window of window_hours hours ending at at_hour.
CREATE OR REPLACE TEMP MACRO in_window(x, at_hour, window_hours) AS
    hour_number(x) BETWEEN hour_number(at_hour) - window_hours + 1 AND hour_number(at_hour);

-- The arithmetic of the fill price and the default N, which the hour's
-- transform shares (sql/transform/5-gold.sql). The units of a price level that
-- are among the cheapest n_units, where up_to_units are listed at or below it:
CREATE OR REPLACE TEMP MACRO units_taken(level_units, up_to_units, n_units) AS
    least(level_units, greatest(n_units - (up_to_units - level_units), 0));

-- The average price of taken_units units that cost total_cost, held to two
-- decimal places of copper and rounded half away from zero, with the units;
-- null for no units, and for a price past what DECIMAL(18, 2) holds, so that
-- one impossible listing stops no hour. The rounding is integer arithmetic, so
-- a half is never at the mercy of a float.
CREATE OR REPLACE TEMP MACRO fill_of(total_cost, taken_units) AS
    CASE WHEN taken_units > 0
          AND (2 * 100 * total_cost + taken_units) // (2 * taken_units) < 1000000000000000000
    THEN struct_pack(
        price := CAST(
            CAST((2 * 100 * total_cost + taken_units) // (2 * taken_units) AS BIGINT) * 0.01
            AS DECIMAL(18, 2)),
        units := CAST(taken_units AS UBIGINT))
    END;

-- The default N of a group of hourly sold estimates: their median, rounded up
-- and at least 1; 1 where there are none.
CREATE OR REPLACE TEMP MACRO default_n_of(hourly_sold) AS
    CAST(greatest(1, ceil(coalesce(median(hourly_sold), 0))) AS UINTEGER);

-- The average unit price of the cheapest n_units units listed at at_hour, held
-- to two decimal places of copper and rounded half away from zero, with the
-- units it covers: fewer than n_units where fewer are listed. Null where none
-- are listed or the column cannot hold the price (fill_of). An n_units below 1,
-- or not a whole number, is refused.
CREATE OR REPLACE TEMP MACRO fill_price(item_id, at_hour, n_units) AS (
    WITH asked AS (
        SELECT CAST(n_units AS HUGEINT) AS n, n_units = CAST(n_units AS HUGEINT) AS whole
    ),
    levels AS (
        SELECT lvl.unit_price, lvl.units, sum(lvl.units) OVER (ORDER BY lvl.unit_price) AS up_to
        FROM gold.price_level_hour lvl
        WHERE lvl.item = item_id AND lvl.hour = at_hour
    ),
    taken AS (
        SELECT unit_price, units_taken(units, up_to, want.n) AS units
        FROM levels CROSS JOIN asked want
    ),
    total AS (
        SELECT sum(units) AS units, sum(CAST(unit_price AS HUGEINT) * units) AS cost
        FROM taken
    )
    SELECT CASE
        WHEN want.n < 1 THEN error('fill_price: N must be at least 1')
        WHEN NOT want.whole THEN error('fill_price: N must be a whole number of units')
        ELSE fill_of(filled.cost, filled.units)
    END
    FROM total filled CROSS JOIN asked want
);

-- The default N at at_hour: the median hourly sold estimate of the item over
-- the hours held in the window ending at at_hour, with a span of 1, rounded up
-- and at least 1; 1 where the window holds no hour to count.
CREATE OR REPLACE TEMP MACRO default_n(item_id, at_hour) AS (
    SELECT default_n_of(sold)
    FROM (
        SELECT coalesce(flow.sold_estimate_units, 0) AS sold
        FROM held_hour held
        LEFT JOIN (SELECT hist.hour, hist.sold_estimate_units
                FROM gold.item_hour hist WHERE hist.item = item_id) flow
               ON flow.hour = held.hour
        WHERE held.hour_no BETWEEN hour_number(at_hour) - default_n_window_hours() + 1
                               AND hour_number(at_hour)
          AND held.span = 1
    )
);

-- What each item sold over the hours held in the turnover window ending at
-- at_hour, with a span of 1: the sold estimates' total and how many hours
-- those are, which the mean hourly sold estimate divides it by. An hour in
-- which the item has no row counts, and it sold nothing in it; an item with no
-- row in any of them has none here.
CREATE OR REPLACE TEMP MACRO turnover(at_hour) AS TABLE
    WITH asked AS (SELECT at_hour AS asked_hour)
    SELECT flow.item, sum(flow.sold_estimate_units) AS sold,
           any_value(counted.hours) AS hours_counted
    FROM asked
    CROSS JOIN gold.item_hour flow
    CROSS JOIN (
        SELECT count(*) AS hours
        FROM asked CROSS JOIN held_hour held
        WHERE in_window(held.hour, asked_hour, turnover_window_hours()) AND held.span = 1
    ) counted
    WHERE in_window(flow.hour, asked_hour, turnover_window_hours()) AND flow.span = 1
    GROUP BY flow.item;

-- The depth ladder of an item at at_hour: each price from the lowest up, with
-- the units listed at it, the units at or below it and the hours those last:
-- the units at or below divided by the mean hourly sold estimate over the
-- hours held in the turnover window, with a span of 1. The hours are null
-- where the item sold nothing in the window (*no sales seen*). The ladder
-- stops at the first price whose hours reach the cut-off, which it shows, or
-- at the last price.
CREATE OR REPLACE TEMP MACRO depth_ladder(item_id, at_hour) AS TABLE
    WITH asked AS (SELECT item_id AS asked_item, at_hour AS asked_hour),
    levels AS (
        SELECT lvl.unit_price, lvl.units,
               CAST(sum(lvl.units) OVER (ORDER BY lvl.unit_price) AS UBIGINT) AS units_at_or_below
        FROM asked CROSS JOIN gold.price_level_hour lvl
        WHERE lvl.item = asked_item AND lvl.hour = asked_hour
    ),
    -- One row, whether or not the item sold: DuckDB allows only an inner join
    -- on a caller's column.
    sales AS (
        SELECT any_value(moved.sold) AS sold, any_value(moved.hours_counted) AS hours_counted
        FROM asked CROSS JOIN turnover((SELECT asked_hour FROM asked)) moved
        WHERE moved.item = asked_item
    ),
    timed AS (
        SELECT level.*,
               CASE WHEN sales.sold > 0
                    THEN CAST(level.units_at_or_below AS DOUBLE) * sales.hours_counted / sales.sold
               END AS hours
        FROM levels level CROSS JOIN sales
    ),
    stopped AS (
        SELECT *,
               coalesce(bool_or(hours >= depth_ladder_cutoff_hours()) OVER (
                   ORDER BY unit_price ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING),
                   false) AS after_cutoff
        FROM timed
    )
    SELECT unit_price, units, units_at_or_below, hours
    FROM stopped
    WHERE NOT after_cutoff
    ORDER BY unit_price;

-- Each item's hours, with its name: the lowest price, the units listed and
-- the flows of every hour held in gold, and the fill price at the hour's
-- default N. The fill price at another N and the ladder of an hour are
-- fill_price and depth_ladder at it.
CREATE OR REPLACE TEMP VIEW hourly_history AS
SELECT i.item, coalesce(r.name, CAST(i.item AS VARCHAR)) AS name, i.hour, i.lowest,
       i.units_listed, i.listings, i.posted_units, i.sold_floor_units,
       i.sold_estimate_units, i.expired_units, i.cancelled_units, i.span,
       i.default_n, i.fill_price, i.fill_units
FROM gold.item_hour i
LEFT JOIN reference.item r ON r.item = i.item;

-- Each item's closed days, with its name.
CREATE OR REPLACE TEMP VIEW daily_summary AS
SELECT d.item, coalesce(r.name, CAST(d.item AS VARCHAR)) AS name, d.day, d.lowest,
       d.median_fill_price, d.default_n, d.posted_units, d.sold_floor_units,
       d.sold_estimate_units, d.hours_held
FROM gold.item_day d
LEFT JOIN reference.item r ON r.item = d.item;

-- Each item at the latest hour: the reference columns (the name is the item's
-- ID until a response gives one), the lowest price, the units listed, the
-- default N, the fill price at it with the units it covers, and each flow's
-- total over every hour held in the turnover window, a missed hour counting
-- for nothing. A total is null where the window holds no figure for it.
CREATE OR REPLACE TEMP VIEW profile AS
WITH latest AS (
    SELECT max(hour) AS hour FROM gold.item_hour
),
listed AS (
    SELECT i.item, i.hour, i.lowest, i.units_listed,
           default_n(i.item, i.hour) AS default_n
    FROM gold.item_hour i
    JOIN latest l ON l.hour = i.hour
),
priced AS (
    SELECT l.*, fill_price(l.item, l.hour, l.default_n) AS fill
    FROM listed l
),
totals AS (
    SELECT i.item,
           sum(i.posted_units) AS posted_units,
           sum(i.sold_floor_units) AS sold_floor_units,
           sum(i.sold_estimate_units) AS sold_estimate_units,
           sum(i.expired_units) AS expired_units,
           sum(i.cancelled_units) AS cancelled_units
    FROM gold.item_hour i
    JOIN latest l
      ON hour_number(i.hour) BETWEEN hour_number(l.hour) - turnover_window_hours() + 1
                                 AND hour_number(l.hour)
    GROUP BY i.item
)
SELECT p.item,
       coalesce(r.name, CAST(p.item AS VARCHAR)) AS name,
       r.class, r.subclass, r.vendor_sell_price,
       p.hour, p.lowest, p.units_listed, p.default_n,
       struct_extract(p.fill, 'price') AS fill_price,
       struct_extract(p.fill, 'units') AS fill_units,
       t.posted_units, t.sold_floor_units, t.sold_estimate_units,
       t.expired_units, t.cancelled_units
FROM priced p
LEFT JOIN reference.item r ON r.item = p.item
LEFT JOIN totals t ON t.item = p.item;

-- The hours a fill price is stored for in the usual price window ending at
-- at_hour, and whether each is a counting hour: one whose fill price covers
-- its own default N in full.
CREATE OR REPLACE TEMP MACRO window_fills(at_hour) AS TABLE
    WITH asked AS (SELECT at_hour AS asked_hour)
    SELECT hist.item, hist.hour, hist.fill_price, hist.fill_units >= hist.default_n AS counting
    FROM asked CROSS JOIN gold.item_hour hist
    WHERE in_window(hist.hour, asked_hour, usual_price_window_hours())
      AND hist.fill_price IS NOT NULL;

-- Each item's usual price at at_hour and what the screen derives from it, for
-- the items that have one: the median of its counting hours' fill prices
-- (`price`), their 25th and 75th percentiles, the buy line, the counting
-- hours, and what a unit sells for at the usual price after the auction cut
-- (`net`). A quartile of n values lies a whole number of quarters of the way
-- between two of them, and the fill prices have two decimal places, so four
-- hold it exactly; `net` is exact too, and each of the others is rounded once,
-- half away from zero, as a cast from decimal to decimal rounds. DuckDB
-- interpolates a quartile in floating point, so one above about 10^11 copper,
-- the most a character holds, can be slightly out.
CREATE OR REPLACE TEMP MACRO usual_prices(at_hour) AS TABLE
    SELECT item,
           CAST(quartile[2] AS DECIMAL(18, 2)) AS price,
           CAST(quartile[1] AS DECIMAL(18, 2)) AS p25,
           CAST(quartile[3] AS DECIMAL(18, 2)) AS p75,
           CAST(quartile[2] * (1 - auction_cut() - least_margin()) AS DECIMAL(18, 2)) AS buy_line,
           quartile[2] * (1 - auction_cut()) AS net,
           hours
    FROM (
        SELECT item,
               quantile_cont(CAST(fill_price AS DECIMAL(22, 4)), [0.25, 0.5, 0.75]) AS quartile,
               CAST(count(*) AS UINTEGER) AS hours
        FROM window_fills(at_hour)
        WHERE counting
        GROUP BY item
    )
    WHERE hours >= least_usual_price_hours();

-- Each item's dip hours and hours compared at at_hour, for the items with a
-- usual price at it: of the counting hours, and at_hour itself where it has a
-- fill price and is not one, how many had a fill price at or below at_hour's
-- buy line (`hours`), and how many there are (`compared`).
CREATE OR REPLACE TEMP MACRO window_dips(at_hour) AS TABLE
    WITH asked AS (SELECT at_hour AS asked_hour)
    SELECT fills.item,
           CAST(count(*) FILTER (WHERE fills.fill_price <= usual.buy_line) AS UINTEGER) AS hours,
           CAST(count(*) AS UINTEGER) AS compared
    FROM asked
    CROSS JOIN window_fills((SELECT asked_hour FROM asked)) fills
    JOIN usual_prices((SELECT asked_hour FROM asked)) usual ON usual.item = fills.item
    WHERE fills.counting OR hour_number(fills.hour) = hour_number(asked_hour)
    GROUP BY fills.item;

-- The usual price of one item at at_hour: null where it has none.
CREATE OR REPLACE TEMP MACRO usual_price(item_id, at_hour) AS (
    SELECT struct_pack(price := asked_usual.price, p25 := asked_usual.p25,
                       p75 := asked_usual.p75, hours := asked_usual.hours)
    FROM usual_prices(at_hour) asked_usual
    WHERE asked_usual.item = item_id
);

-- The dip hours and hours compared of one item at at_hour: null where it has
-- no usual price.
CREATE OR REPLACE TEMP MACRO dip_hours(item_id, at_hour) AS (
    SELECT struct_pack(hours := asked_dips.hours, compared := asked_dips.compared)
    FROM window_dips(at_hour) asked_dips
    WHERE asked_dips.item = item_id
);

-- The opportunities at the latest hour, ranked by margin: the high-volume
-- items whose fill price is at or below the buy line. The comparisons are made
-- in decimals and integers, so that a figure at a limit is at it. The margins
-- are worked out from `net` and rounded once.
CREATE OR REPLACE TEMP VIEW opportunity AS
WITH priced AS (
    SELECT now.item, now.hour, now.fill_price, now.fill_units, now.default_n,
           usual.price AS usual_price, usual.p25 AS usual_p25, usual.p75 AS usual_p75,
           usual.buy_line,
           usual.net - now.fill_price AS unrounded_margin,
           sales.sold, sales.hours_counted
    FROM gold.item_hour now
    JOIN usual_prices(latest_hour()) usual ON usual.item = now.item
    JOIN turnover(latest_hour()) sales ON sales.item = now.item
    WHERE now.hour = latest_hour()
      AND now.fill_price <= usual.buy_line
      AND CAST(sales.sold AS DECIMAL(20, 0)) * usual.price
          >= least_gold_per_hour() * sales.hours_counted
),
cheaper AS (
    SELECT lvl.item, sum(lvl.units) AS units
    FROM gold.price_level_hour lvl
    JOIN priced p ON p.item = lvl.item AND p.hour = lvl.hour
    WHERE lvl.unit_price < p.usual_price
    GROUP BY lvl.item
)
SELECT p.item, coalesce(r.name, CAST(p.item AS VARCHAR)) AS name, p.hour,
       p.fill_price, p.fill_units, p.default_n,
       p.usual_price, p.usual_p25, p.usual_p75, p.buy_line,
       CAST(p.unrounded_margin AS DECIMAL(18, 2)) AS margin_per_unit,
       CAST(p.unrounded_margin * CAST(p.fill_units AS DECIMAL(12, 0)) AS DECIMAL(38, 2)) AS margin,
       CAST(p.usual_p25 - p.fill_price AS DOUBLE)
           / nullif(CAST(p.usual_p75 - p.usual_p25 AS DOUBLE), 0) AS below_range,
       CAST(p.usual_p75 - p.usual_p25 AS DOUBLE) / CAST(p.usual_price AS DOUBLE) AS volatility,
       CAST(p.sold AS DOUBLE) / p.hours_counted AS hourly_sales_units,
       CAST(p.sold AS DOUBLE) * CAST(p.usual_price AS DOUBLE) / p.hours_counted AS hourly_sales_copper,
       CAST(coalesce(c.units, 0) AS DOUBLE) * p.hours_counted / p.sold AS resell_hours,
       d.hours AS dip_hours, d.compared AS hours_compared,
       CASE WHEN d.hours >= lasting_dip_share() * d.compared THEN 'lasting' ELSE 'one-off' END
           AS opportunity_kind
FROM priced p
JOIN window_dips(latest_hour()) d ON d.item = p.item
LEFT JOIN cheaper c ON c.item = p.item
LEFT JOIN reference.item r ON r.item = p.item
ORDER BY margin DESC, p.item;

-- Each price level at the latest hour below what a vendor pays for the item,
-- ranked by profit. A vendor sell price of 0 is no price, and has no level
-- below it.
CREATE OR REPLACE TEMP VIEW below_vendor AS
SELECT lvl.item, coalesce(r.name, CAST(lvl.item AS VARCHAR)) AS name, lvl.hour,
       r.vendor_sell_price, lvl.unit_price, lvl.units, lvl.listings,
       CAST((r.vendor_sell_price - lvl.unit_price) * lvl.units AS UBIGINT) AS profit
FROM gold.price_level_hour lvl
JOIN reference.item r ON r.item = lvl.item
WHERE lvl.hour = latest_hour()
  AND lvl.unit_price < r.vendor_sell_price
ORDER BY profit DESC, lvl.item, lvl.unit_price;

-- Each item whose lowest price was below what a vendor pays for it in an hour
-- held in the usual price window ending at the latest hour, with those hours
-- and the units below it in them, ranked by hours.
CREATE OR REPLACE TEMP VIEW below_vendor_often AS
WITH below AS (
    SELECT i.item, i.hour, r.name, r.vendor_sell_price
    FROM gold.item_hour i
    JOIN reference.item r ON r.item = i.item
    WHERE in_window(i.hour, latest_hour(), usual_price_window_hours())
      AND i.lowest < r.vendor_sell_price
)
SELECT b.item, coalesce(any_value(b.name), CAST(b.item AS VARCHAR)) AS name,
       any_value(b.vendor_sell_price) AS vendor_sell_price,
       CAST(count(DISTINCT b.hour) AS UINTEGER) AS hours_below_vendor,
       CAST(sum(lvl.units) AS UBIGINT) AS units_below_vendor
FROM below b
JOIN gold.price_level_hour lvl ON lvl.item = b.item AND lvl.hour = b.hour
WHERE lvl.unit_price < b.vendor_sell_price
GROUP BY b.item
ORDER BY hours_below_vendor DESC, b.item;
