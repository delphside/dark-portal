//! The default N and the fill price the transform stores with each hour
//! (`gold.item_hour`, 5.4.2 *`gold`*, `docs/5.4.2-storage-schema.md`), and
//! migration 7, which adds their columns. Expectations are worked out by hand
//! from `docs/5.2.3-consumable-profiles.md` on constructed snapshots.

use std::collections::BTreeMap;

use super::test_support::*;
use crate::error::Severity;
use crate::lake::{ITEM_HOUR_COLUMNS, Lake};

/// Item 1's stored columns by hour: default N, fill price, fill units, null as
/// `NULL`.
fn stored(lake: &Lake) -> Vec<String> {
    lake.connection()
        .prepare(
            "SELECT concat_ws(' ', hour_number(hour) - hour_number(min(hour) OVER ()), \
                 coalesce(CAST(default_n AS VARCHAR), 'NULL'), \
                 coalesce(CAST(fill_price AS VARCHAR), 'NULL'), \
                 coalesce(CAST(fill_units AS VARCHAR), 'NULL')) \
             FROM gold.item_hour WHERE item = 1 ORDER BY hour",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The rows from hour `n` on whose stored columns are not what the profile's
/// macros give.
fn unlike_the_macros(lake: &Lake, n: i64) -> Vec<String> {
    texts(
        lake.connection(),
        &format!(
            "SELECT * FROM (SELECT *, default_n(item, hour) AS n, \
                 fill_price(item, hour, default_n(item, hour)) AS f FROM gold.item_hour) \
             WHERE hour_number(hour) >= {} \
               AND (default_n IS DISTINCT FROM n OR fill_price IS DISTINCT FROM f['price'] \
                    OR fill_units IS DISTINCT FROM f['units'])",
            h(n).0
        ),
    )
}

fn run(w: &World) {
    let report = w.run();
    // A test that misses an hour is told so; nothing else is amiss.
    for warning in &report.warnings {
        assert_eq!(warning.reason, "HOUR_MISSED", "{report:#?}");
    }
    assert!(report.outcome <= Severity::Warning, "{report:#?}");
}

/// Item 2, listed in every hour, so that each is held.
fn anchor() -> L {
    l(1, 10, 1).item(2)
}

#[test]
fn item_hour_stores_the_default_n_and_the_fill_price_at_it() {
    // TD-T. Each hour's listings of item 1 are gone by the next, sold.
    let w = World::new("fill-stored");
    w.snapshot(9, &[anchor(), l(5, 100, 3)])
        .snapshot(10, &[anchor(), l(11, 1, 1), l(12, 2, 1), l(13, 2, 1)])
        .snapshot(11, &[anchor(), l(14, 50, 2)])
        .snapshot(12, &[anchor()])
        .snapshot(14, &[anchor(), l(15, 7, 4)]);
    run(&w);
    let lake = w.open();
    assert_eq!(
        stored(&lake),
        [
            // The first hour collected: no hour to count, so 1.
            "0 1 100.00 1",
            // 3 sold: (1 + 2 + 2) / 3 = 1.666...
            "1 3 1.67 3",
            // 3 sold again, and 2 listed.
            "2 3 50.00 2",
            // 2 sold and none listed.
            "3 3 NULL NULL",
            // After a gap: the median of 3, 3 and 2, the span-2 hour left out.
            "5 3 7.00 3",
        ]
    );
    assert_eq!(unlike_the_macros(&lake, 0), Vec::<String>::new());
}

#[test]
fn sales_over_a_gap_are_left_out_of_the_default_n_stored_from_then_on() {
    // 2 sold in hour 1, 40 over the gap and 9 in hour 4. At hour 3 it is 2,
    // where the median with the 40 is 21; at hour 4 that of 2 and 9, rounded
    // up, where with the 40 it is 9.
    let w = World::new("fill-gap");
    w.snapshot(0, &[anchor(), l(5, 100, 2)])
        .snapshot(1, &[anchor(), l(11, 100, 40)])
        .snapshot(3, &[anchor(), l(12, 100, 9)])
        .snapshot(4, &[anchor(), l(13, 100, 50)]);
    run(&w);
    let lake = w.open();
    assert_eq!(
        stored(&lake),
        [
            "0 1 100.00 1",
            "1 2 100.00 2",
            "3 2 100.00 2",
            "4 6 100.00 6"
        ]
    );
    assert_eq!(unlike_the_macros(&lake, 0), Vec::<String>::new());
}

#[test]
fn item_hour_fill_price_rounds_half_away_from_zero_to_two_decimals() {
    // 8 sold, and 7 at 100 with 1 at 101: 801 / 8 = 100.125.
    let w = World::new("fill-half");
    w.snapshot(9, &[anchor(), l(5, 100, 8)])
        .snapshot(10, &[anchor(), l(11, 100, 7), l(12, 101, 1)]);
    run(&w);
    assert_eq!(stored(&w.open())[1], "1 8 100.13 8");
}

#[test]
fn an_hour_held_without_a_row_for_the_item_counts_as_nothing_sold() {
    // Hours 1 to 5 count for hour 5. Item 1 has rows in the last two, 0 and 4
    // sold, whose median is 2; with the three hours it has no row in it is 0.
    let w = World::new("fill-no-row");
    for n in 0..4 {
        w.snapshot(n, &[anchor()]);
    }
    w.snapshot(4, &[anchor(), l(5, 100, 4)])
        .snapshot(5, &[anchor()]);
    run(&w);
    let lake = w.open();
    assert_eq!(stored(&lake), ["0 1 100.00 1", "1 1 NULL NULL"]);
    assert_eq!(unlike_the_macros(&lake, 0), Vec::<String>::new());
}

#[test]
fn a_price_past_what_the_column_holds_is_no_fill_price_and_stops_no_hour() {
    let w = World::new("fill-too-dear");
    let most = 9_999_999_999_999_999;
    w.snapshot(0, &[anchor(), l(5, most, 1), l(6, most + 1, 1).item(3)]);
    run(&w);
    let lake = w.open();
    assert_eq!(stored(&lake), ["0 1 9999999999999999.00 1"]);
    assert_eq!(
        texts(
            lake.connection(),
            "SELECT lowest, fill_price, fill_units FROM gold.item_hour WHERE item = 3"
        ),
        ["{'lowest': 10000000000000000, 'fill_price': NULL, 'fill_units': NULL}"]
    );
    assert_eq!(unlike_the_macros(&lake, 0), Vec::<String>::new());
}

#[test]
fn stored_default_n_is_over_the_window_ending_at_the_hour() {
    // 3 sold in hour 1; gold holds an hour 167 before it, 500 sold, and one
    // 168 before it, 1000 sold. The window holds the first alone, so the
    // median is of 3 and 500: 251.5, rounded up.
    let w = World::new("fill-window");
    w.snapshot(0, &[anchor(), l(5, 100, 3)]);
    run(&w);
    let at = |n: i64| crate::collect::snapshot::timestamp(h(n).start().unwrap());
    w.open()
        .execute(
            &format!(
                "INSERT INTO gold.item_hour {ITEM_HOUR_COLUMNS} VALUES \
                 (1, {}, 5, 1, 1, 0, 0, 1000, 0, 0, 1), (1, {}, 5, 1, 1, 0, 0, 500, 0, 0, 1);",
                at(1 - 168),
                at(1 - 167)
            ),
            "seeding old hours",
        )
        .unwrap();
    w.snapshot(1, &[anchor(), l(6, 100, 900)]);
    run(&w);
    let lake = w.open();
    assert_eq!(stored(&lake).last().unwrap(), "168 252 100.00 252");
    assert_eq!(unlike_the_macros(&lake, 1), Vec::<String>::new());
}

// ----------------------------------------------------------- the migration

/// Hours `from..to` of item 1, each listing 10 units that the next has sold,
/// with a sell-out at hour 5 and hour 8 missed.
fn stream(w: &World, from: i64, to: i64) {
    for n in (from..to).filter(|n| *n != 8) {
        let mut listings = vec![anchor()];
        if n != 5 {
            listings.push(l(100 + u64::try_from(n).unwrap(), 1000, 10));
        }
        w.snapshot(n, &listings);
    }
}

/// Every table's rows but the migration record's and the times runs were made
/// at, `gold.item_hour`'s with the columns it had before migration 7.
fn contents(lake: &Lake) -> BTreeMap<String, Vec<String>> {
    let tables: Vec<String> = lake
        .connection()
        .prepare(
            "SELECT table_schema || '.' || table_name FROM information_schema.tables \
             WHERE table_catalog = 'lake' AND table_name <> 'migration'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(tables.len() > 8, "{tables:?}");
    tables
        .into_iter()
        .map(|table| {
            let columns = match table.as_str() {
                "gold.item_hour" => ITEM_HOUR_COLUMNS.trim_matches(['(', ')']),
                "meta.processed" => "market, hour, bronze_file, span",
                "meta.gap" => "market, hour",
                _ => "*",
            };
            let rows = texts(lake.connection(), &format!("SELECT {columns} FROM {table}"));
            (table, rows)
        })
        .collect()
}

fn item_hour_columns(lake: &Lake) -> Vec<String> {
    texts(
        lake.connection(),
        "SELECT column_name, column_type, \"null\" FROM (DESCRIBE gold.item_hour)",
    )
}

/// A world of twelve hours whose lake is at migration 6.
fn at_migration_6(name: &str) -> World {
    let w = World::new(name);
    stream(&w, 0, 12);
    run(&w);
    let lake = w.open();
    before_migration_7(&lake);
    // It is what an older `dp` made.
    let older = World::unmigrated(&format!("{name}-older"));
    let older = older.open_unmigrated();
    older.migrate_first(6, chrono::Utc::now()).unwrap();
    assert_eq!(item_hour_columns(&lake), item_hour_columns(&older));
    w
}

#[test]
fn migration_7_adds_the_three_columns_null_and_changes_nothing_else_once() {
    let w = at_migration_6("migration-7-adds");
    let lake = w.open_unmigrated();
    let before = contents(&lake);
    assert!(before["gold.item_hour"].len() > 20);
    assert_eq!(lake.migrate(chrono::Utc::now()).unwrap(), [7]);
    assert_eq!(contents(&lake), before);
    let count = |query: &str| texts(lake.connection(), query);
    assert_eq!(
        count(
            "SELECT count(*) AS n FROM gold.item_hour \
             WHERE default_n IS NOT NULL OR fill_price IS NOT NULL OR fill_units IS NOT NULL"
        ),
        ["{'n': 0}"]
    );
    // The columns, as a lake made afresh has them.
    let fresh = World::new("migration-7-fresh").open_unmigrated();
    assert_eq!(item_hour_columns(&lake), item_hour_columns(&fresh));

    assert_eq!(lake.migrate(chrono::Utc::now()).unwrap(), Vec::<u32>::new());
    assert_eq!(contents(&lake), before);
    assert_eq!(
        count("SELECT count(*) AS n FROM meta.migration WHERE version = 7"),
        ["{'n': 1}"]
    );
}

#[test]
fn hours_after_migration_7_fill_and_give_a_usual_price_at_the_least_hours() {
    // The least hours is set to 5, so that five hours after the migration
    // give a usual price and four do not.
    let w = at_migration_6("migration-7-fills");
    w.open_unmigrated().migrate(chrono::Utc::now()).unwrap();
    let screened = |least_met: bool| {
        let lake = w.open();
        lake.execute(
            "CREATE OR REPLACE TEMP MACRO least_usual_price_hours() AS 5;",
            "setting the least hours",
        )
        .unwrap();
        let found = texts(
            lake.connection(),
            "SELECT usual_price(1, latest_hour()) AS usual, dip_hours(1, latest_hour()) AS dips",
        );
        let expected = if least_met {
            // Over the five hours since the migration alone.
            "{'usual': {'price': 1000.00, 'p25': 1000.00, 'p75': 1000.00, 'hours': 5}, \
             'dips': {'hours': 0, 'compared': 5}}"
        } else {
            "{'usual': NULL, 'dips': NULL}"
        };
        assert_eq!(found, [expected]);
        lake
    };
    stream(&w, 12, 16);
    run(&w);
    screened(false);
    stream(&w, 16, 17);
    run(&w);
    let lake = screened(true);
    assert_eq!(unlike_the_macros(&lake, 12), Vec::<String>::new());
    let rows = stored(&lake);
    assert_eq!(rows.len(), 16);
    // The default N is from the sold estimates the old hours always had.
    for (n, row) in rows.iter().enumerate() {
        let filled = row.ends_with(" 10 1000.00 10");
        assert_eq!(filled, n >= 11, "{row}");
        assert_eq!(!filled, row.ends_with(" NULL NULL NULL"), "{row}");
    }
}

#[test]
fn rebuilt_lake_equals_the_live_one_but_for_the_columns_before_the_migration() {
    let live = at_migration_6("migration-7-live");
    live.open_unmigrated().migrate(chrono::Utc::now()).unwrap();
    stream(&live, 12, 15);
    run(&live);
    let rebuilt = World::new("migration-7-rebuilt");
    stream(&rebuilt, 0, 15);
    run(&rebuilt);
    let (live, rebuilt) = (live.open(), rebuilt.open());
    assert_eq!(contents(&live), contents(&rebuilt));
    assert_eq!(unlike_the_macros(&rebuilt, 0), Vec::<String>::new());
    let (from_live, from_rebuilt) = (stored(&live), stored(&rebuilt));
    assert_eq!(from_live[11..], from_rebuilt[11..]);
    assert!(
        from_live[..11]
            .iter()
            .all(|r| r.ends_with("NULL NULL NULL"))
    );
    assert!(from_rebuilt.iter().all(|r| !r.ends_with("NULL NULL NULL")));
}
