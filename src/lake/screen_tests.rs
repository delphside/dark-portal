//! The opportunity screen (`docs/5.2.4-opportunity-screen.md`), over gold rows
//! seeded directly: each expectation is worked out by hand from the rules, on
//! the test design's datasets (`test-design-opportunity-screen.md`, TD-…).
//!
//! The datasets with worked figures run at the settings they were worked at
//! ([`WORKED`]); a dataset that sits on a setting's boundary is generated from
//! what the settings macros return, so it follows a setting that changes.

use std::path::PathBuf;

use super::{Backend, ITEM_HOUR_COLUMNS, Lake};
use crate::collect::snapshot::timestamp;
use crate::types::Hour;

/// Hour 0 of the tests' own count: 2027-01-15 08:00 UTC.
const BASE: i64 = 500_000;

/// The settings the worked datasets were worked at.
const WORKED: [(&str, &str); 7] = [
    ("usual_price_window_hours", "336"),
    ("least_usual_price_hours", "72"),
    ("auction_cut", "0.05"),
    ("least_margin", "0.05"),
    ("least_gold_per_hour", "1000000"),
    ("lasting_dip_share", "0.10"),
    ("turnover_window_hours", "24"),
];

fn at(n: i64) -> String {
    timestamp(Hour(BASE + n).start().unwrap())
}

/// One `gold.item_hour` row, a counting hour unless changed.
#[derive(Debug, Clone)]
struct Row {
    item: u32,
    n: i64,
    /// The stored fill price, as SQL; `None` for a sell-out.
    fill: Option<String>,
    units: u64,
    default_n: u64,
    sold: u64,
    span: Option<u16>,
    lowest: Option<u64>,
}

/// Item 1 at hour `n` with a fill price that covers its default N of 1000,
/// with 1000 sold.
fn full(n: i64, fill: impl ToString) -> Row {
    Row {
        item: 1,
        n,
        fill: Some(fill.to_string()),
        units: 1000,
        default_n: 1000,
        sold: 1000,
        span: Some(1),
        lowest: Some(1),
    }
}

impl Row {
    fn item(self, item: u32) -> Row {
        Row { item, ..self }
    }

    /// Of a default N of `n`, which it covers and which sold.
    fn of(self, n: u64) -> Row {
        Row {
            units: n,
            default_n: n,
            sold: n,
            ..self
        }
    }

    fn covering(self, units: u64) -> Row {
        Row { units, ..self }
    }

    fn sold(self, sold: u64) -> Row {
        Row { sold, ..self }
    }

    fn span(self, span: Option<u16>) -> Row {
        Row { span, ..self }
    }

    fn lowest(self, lowest: Option<u64>) -> Row {
        Row { lowest, ..self }
    }

    fn sold_out(self) -> Row {
        Row {
            fill: None,
            lowest: None,
            units: 0,
            ..self
        }
    }
}

struct Screen {
    lake: Lake,
    dir: PathBuf,
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Screen {
    /// A lake with the settings `dp` ships.
    fn shipped(name: &str) -> Screen {
        let dir = std::env::temp_dir().join(format!("dp-screen-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lake = Lake::open(
            &Backend::PlainFile(dir.join("lake.duckdb")),
            &dir.join("tmp"),
        )
        .unwrap();
        lake.migrate(chrono::Utc::now()).unwrap();
        lake.load_profiles().unwrap();
        Screen { lake, dir }
    }

    /// A lake with the settings the worked datasets were worked at.
    fn worked(name: &str) -> Screen {
        Screen::with(name, &WORKED)
    }

    fn with(name: &str, settings: &[(&str, &str)]) -> Screen {
        let screen = Screen::shipped(name);
        for (name, value) in settings {
            screen.execute(&format!(
                "CREATE OR REPLACE TEMP MACRO {name}() AS {value};"
            ));
        }
        screen
    }

    fn execute(&self, sql: &str) {
        self.lake.execute(sql, "seeding").unwrap();
    }

    fn seed(&self, rows: &[Row]) -> &Screen {
        let or_null = |value: Option<String>| value.unwrap_or("NULL".to_owned());
        let columns = ITEM_HOUR_COLUMNS.replace(')', ", default_n, fill_price, fill_units)");
        let values: Vec<String> = rows
            .iter()
            .map(|r| {
                // The first hour collected has no flows.
                let sold = or_null(r.span.map(|_| r.sold.to_string()));
                let zero = or_null(r.span.map(|_| "0".to_owned()));
                format!(
                    "({}, {}, {}, {}, 1, {zero}, {zero}, {sold}, {zero}, {zero}, {}, {}, {}, {})",
                    r.item,
                    at(r.n),
                    or_null(r.lowest.map(|l| l.to_string())),
                    r.units,
                    or_null(r.span.map(|s| s.to_string())),
                    r.default_n,
                    or_null(r.fill.clone()),
                    or_null(r.fill.as_ref().map(|_| r.units.to_string())),
                )
            })
            .collect();
        self.execute(&format!(
            "INSERT INTO gold.item_hour {columns} VALUES {};",
            values.join(", ")
        ));
        self
    }

    /// Price levels: price, units, listings.
    fn levels(&self, item: u32, n: i64, levels: &[(u64, u32, u32)]) -> &Screen {
        for (price, units, listings) in levels {
            self.execute(&format!(
                "INSERT INTO gold.price_level_hour VALUES ({item}, {}, {price}, {units}, {listings});",
                at(n)
            ));
        }
        self
    }

    /// The row of an hour with these price levels, its fill price theirs at
    /// `row.default_n`, as the transform stores it.
    fn listed(&self, row: Row, levels: &[(u64, u32)]) -> &Screen {
        let with_listings: Vec<(u64, u32, u32)> = levels.iter().map(|(p, u)| (*p, *u, 1)).collect();
        self.levels(row.item, row.n, &with_listings);
        let (fill, units): (String, u64) = self
            .lake
            .connection()
            .query_row(
                &format!(
                    "SELECT CAST(f['price'] AS VARCHAR), f['units'] \
                     FROM (SELECT fill_price({}, {}, {}) AS f)",
                    row.item,
                    at(row.n),
                    row.default_n
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let lowest = levels.iter().map(|(price, _)| *price).min();
        self.seed(&[Row {
            fill: Some(fill),
            units,
            lowest,
            ..row
        }])
    }

    fn vendor_pays(&self, item: u32, name: &str, price: u64) -> &Screen {
        self.execute(&format!(
            "INSERT INTO reference.item VALUES ({item}, '{name}', NULL, NULL, {price}, NULL, NULL, now());"
        ));
        self
    }

    /// The query's rows, each value as text and null as `-`.
    fn ask(&self, query: &str) -> Vec<Vec<String>> {
        let mut statement = self.lake.connection().prepare(query).unwrap();
        let mut rows = statement.query([]).unwrap();
        let mut found = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let columns = row.as_ref().column_count();
            found.push(
                (0..columns)
                    .map(|i| {
                        row.get::<_, Option<String>>(i)
                            .unwrap()
                            .unwrap_or("-".to_owned())
                    })
                    .collect(),
            );
        }
        found
    }

    /// The columns of `from`, as text, in the order it gives them.
    fn columns(&self, columns: &str, from: &str) -> Vec<Vec<String>> {
        let cast: Vec<String> = columns
            .split(", ")
            .map(|c| format!("CAST({c} AS VARCHAR)"))
            .collect();
        self.ask(&format!("SELECT {} FROM {from}", cast.join(", ")))
    }

    /// `usual_price` of an item: price, 25th, 75th, counting hours; all `-`
    /// where it is null.
    fn usual(&self, item: u32, n: i64) -> Vec<String> {
        self.columns(
            "u['price'], u['p25'], u['p75'], u['hours']",
            &format!("(SELECT usual_price({item}, {}) AS u)", at(n)),
        )
        .remove(0)
    }

    fn has_usual(&self, item: u32, n: i64) -> bool {
        self.usual(item, n)[0] != "-"
    }

    /// `dip_hours` of an item: hours, compared.
    fn dips(&self, item: u32, n: i64) -> Vec<String> {
        self.columns(
            "d['hours'], d['compared']",
            &format!("(SELECT dip_hours({item}, {}) AS d)", at(n)),
        )
        .remove(0)
    }

    fn screened(&self) -> Vec<String> {
        self.columns("item", "opportunity").concat()
    }

    /// Columns of the one opportunity there is.
    fn only(&self, columns: &str) -> Vec<String> {
        let mut rows = self.columns(columns, "opportunity");
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.remove(0)
    }

    fn number(&self, columns: &str) -> f64 {
        self.only(columns)[0].parse().unwrap()
    }

    /// A setting, as its macro returns it, times `by`: a whole number.
    fn setting(&self, name: &str, by: u64) -> i64 {
        self.lake
            .connection()
            .query_row(
                &format!("SELECT CAST({name}() * {by} AS BIGINT)"),
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn least_hours(&self) -> i64 {
        self.setting("least_usual_price_hours", 1)
    }

    fn window(&self) -> i64 {
        self.setting("usual_price_window_hours", 1)
    }

    /// The buy line of a usual price in whole copper, in hundredths of one.
    fn buy_line(&self, usual: i64) -> i64 {
        usual * (100 - self.setting("auction_cut", 100) - self.setting("least_margin", 100))
    }
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} is not {b}");
}

// --------------------------------------------------------------- the datasets

/// TD-U's hours before the latest, 74: 36 at 1000.00, one at 1050.00 and 37 at
/// 1100.00, for an hour 74 that makes them 75.
fn td_u() -> Vec<Row> {
    let mut rows: Vec<Row> = (0..36).map(|n| full(n, 1000)).collect();
    rows.push(full(36, 1050));
    rows.extend((37..74).map(|n| full(n, 1100)));
    rows
}

/// TD-U with its latest hour's levels: the fill price 945.00, on the buy line.
fn td_u_screen(name: &str) -> Screen {
    let screen = Screen::worked(name);
    screen.seed(&td_u()).listed(
        full(74, 0),
        &[
            (945, 1000),
            (1000, 1500),
            (1049, 500),
            (1050, 700),
            (1100, 2000),
        ],
    );
    screen
}

/// The rows of `counting` hours ending at hour `last`, each at `price`.
fn steady(item: u32, last: i64, counting: i64, price: i64) -> Vec<Row> {
    (last - counting + 1..=last)
        .map(|n| full(n, price).item(item))
        .collect()
}

/// Items at one less than the least hours, at it and one over, each with as
/// many hours that do not count: partial fills, sell-outs and no row (TD-N).
fn least_hours_boundary(screen: &Screen) {
    let least = screen.least_hours();
    let last = 2 * (least + 1);
    // Every hour is held.
    screen.seed(&steady(9, last, last + 1, 5));
    for (item, counting) in [(1, least - 1), (2, least), (3, least + 1)] {
        let mut rows = steady(item, last, counting, 1000);
        for n in 0..=last - counting {
            let row = full(n, 1).item(item);
            match n % 3 {
                0 => rows.push(row.covering(999)),
                1 => rows.push(row.sold_out()),
                _ => {}
            }
        }
        screen.seed(&rows);
    }
    assert!(!screen.has_usual(1, last));
    assert_eq!(screen.usual(2, last)[3], least.to_string());
    assert_eq!(screen.usual(3, last)[3], (least + 1).to_string());
    assert_eq!(screen.usual(2, last)[0], "1000.00");
}

/// Three items with the usual price 2000.00, whose fill prices at the latest
/// hour are 1 copper under the buy line, at it and 0.01 over it.
fn buy_line_boundary(screen: &Screen) {
    let last = screen.least_hours() + 10;
    let line = screen.buy_line(2000);
    assert_eq!(line % 100, 0, "the dataset needs a whole buy line");
    let line = u64::try_from(line / 100).unwrap();
    for (item, levels) in [
        (1, vec![(line - 1, 1000)]),
        (2, vec![(line, 1000)]),
        (3, vec![(line, 990), (line + 1, 10)]),
    ] {
        screen.seed(&steady(item, last - 1, last, 2000));
        screen.listed(full(last, 0).item(item), &levels);
        assert_eq!(screen.usual(item, last)[0], "2000.00");
    }
    assert_eq!(screen.screened(), ["1", "2"]);
    assert_eq!(
        screen.columns(
            "fill_price",
            &format!("gold.item_hour WHERE item = 3 AND hour = {}", at(last))
        ),
        [[format!("{line}.01")]]
    );
}

/// Items selling 100 an hour at a usual price that makes exactly the least
/// gold sold per hour (1), and one copper less (2); the fill price is under
/// both buy lines (TD-H).
fn high_volume_boundary(screen: &Screen) {
    let last = screen.least_hours() + 10;
    let least = screen.setting("least_gold_per_hour", 1);
    let money = |copper: i64| format!("{}.{:02}", copper / 100, copper % 100);
    // The buy line of the lower usual price, rounded down to whole copper.
    let fill = u64::try_from(screen.buy_line(least - 1) / 10_000 - 1).unwrap();
    for (item, usual) in [(1, least), (2, least - 1)] {
        let rows: Vec<Row> = (0..last)
            .map(|n| full(n, money(usual)).item(item).of(100))
            .collect();
        screen.seed(&rows);
        screen.listed(full(last, 0).item(item).of(100), &[(fill, 100)]);
        assert_eq!(screen.usual(item, last)[0], money(usual));
    }
    assert_eq!(screen.screened(), ["1"]);
}

/// TD-K for `dips` dip hours: as many hours compared as make the lasting dip
/// share whole, the usual price 1050.00, and the latest hour a dip.
fn dip_rows(screen: &Screen, item: u32, compared: i64, dips: i64) -> Vec<Row> {
    let dip = screen.buy_line(1050) / 100 - 45;
    let half = compared / 2;
    (0..compared)
        .map(|n| {
            // Back from the latest hour: the dips, then the others by price.
            let back = compared - 1 - n;
            let price = if back < dips {
                dip
            } else if back < half - 1 {
                1000
            } else if back < half + 1 {
                1050
            } else {
                1100
            };
            full(n, price).item(item)
        })
        .collect()
}

/// The hours TD-K compares.
fn compared_hours(screen: &Screen) -> i64 {
    let least = screen.least_hours();
    let share = screen.setting("lasting_dip_share", 100);
    (1..)
        .map(|i| i * 100)
        .find(|h| h * share % 100 == 0 && *h >= least)
        .unwrap()
}

/// Items one dip hour short of the lasting dip share, at it and one over.
fn dip_share_boundary(screen: &Screen) {
    let compared = compared_hours(screen);
    let at_share = compared * screen.setting("lasting_dip_share", 100) / 100;
    for (item, dips) in [(1, at_share - 1), (2, at_share), (3, at_share + 1)] {
        screen.seed(&dip_rows(screen, item, compared, dips));
        assert_eq!(screen.usual(item, compared - 1)[0], "1050.00");
        assert_eq!(
            screen.dips(item, compared - 1),
            [dips.to_string(), compared.to_string()]
        );
    }
    assert_eq!(
        screen.columns("item, opportunity_kind", "opportunity ORDER BY item"),
        [["1", "one-off"], ["2", "lasting"], ["3", "lasting"]]
    );
}

// ------------------------------------------------------------ the usual price

#[test]
fn usual_price_is_null_one_counting_hour_short_of_the_least_and_present_at_it() {
    least_hours_boundary(&Screen::shipped("least-hours"));
}

#[test]
fn usual_price_counts_only_hours_whose_fill_covers_their_full_n() {
    // Partial fills far below, 40 beside 72 counting hours at 1000.
    let screen = Screen::worked("partial");
    let mut rows = steady(1, 111, 72, 1000);
    rows.extend((0..40).map(|n| full(n, 1).covering(999)));
    screen.seed(&rows);
    assert_eq!(
        screen.usual(1, 111),
        ["1000.00", "1000.00", "1000.00", "72"]
    );
}

#[test]
fn usual_price_ignores_sell_outs_and_hours_without_a_row() {
    let screen = Screen::worked("sell-outs");
    let mut rows = steady(1, 111, 72, 1000);
    rows.extend((0..20).map(|n| full(n, 0).sold_out()));
    // Held by another item; item 1 has no row in 20 to 39.
    rows.extend(steady(2, 111, 112, 5));
    screen.seed(&rows);
    assert_eq!(screen.usual(1, 111)[3], "72");
}

#[test]
fn usual_price_window_holds_the_hour_and_the_window_less_one_before_and_no_more() {
    // TD-W: the window's first hour and the hour before it stand out.
    let screen = Screen::shipped("window");
    let window = screen.window();
    let mut rows = steady(1, window, window + 1, 1000);
    rows[0].fill = Some("100000".to_owned());
    rows[1].fill = Some("100000".to_owned());
    screen.seed(&rows);
    assert_eq!(
        screen.usual(1, window),
        [
            "1000.00".to_owned(),
            "1000.00".to_owned(),
            "1000.00".to_owned(),
            window.to_string()
        ]
    );
    // An hour earlier the window holds the first hour in the last's place.
    assert_eq!(screen.usual(1, window - 1)[3], window.to_string());
    assert_eq!(screen.usual(1, window - 2)[3], (window - 1).to_string());
}

#[test]
fn usual_price_counts_the_hour_after_a_gap() {
    // TD-W's second world: one hour missed, and the hour after it, span 2.
    let screen = Screen::shipped("gap");
    let window = screen.window();
    let mut rows = steady(1, window, window + 1, 1000);
    let missed = usize::try_from(window / 2).unwrap();
    rows[missed + 1].span = Some(2);
    rows.remove(missed);
    // The window's first hour is the first collected, whose span is null.
    rows.remove(0);
    rows[0].span = None;
    screen.seed(&rows);
    assert_eq!(screen.usual(1, window)[3], (window - 1).to_string());
}

#[test]
fn usual_price_reads_each_hours_stored_fill_price_at_its_own_n() {
    // TD-N2: 40 hours at a default N of 10 and 37 at 1000. The levels of one
    // hour would give another fill price, which is not read.
    let screen = Screen::worked("own-n");
    let mut rows: Vec<Row> = (0..40).map(|n| full(n, 500).of(10)).collect();
    rows.extend((40..77).map(|n| full(n, 700)));
    screen.seed(&rows).levels(1, 5, &[(9999, 1000, 1)]);
    assert_eq!(screen.usual(1, 76), ["500.00", "500.00", "700.00", "77"]);
}

#[test]
fn usual_price_is_the_median_and_its_range_the_quartiles() {
    // TD-U: 75 hours; index 37 is 1050.00, and 18.5 and 55.5 fall between
    // equal values. One outlier, the latest hour, moves none of them.
    let screen = td_u_screen("median");
    assert_eq!(screen.usual(1, 74), ["1050.00", "1000.00", "1100.00", "75"]);
}

#[test]
fn usual_price_interpolates_and_rounds_half_away_from_zero() {
    // TD-U2: position 35.5 between 1000.00 and 1100.00, and between 1000.00
    // and 1000.01, which is 1000.005.
    let screen = Screen::worked("interpolate");
    for (item, upper) in [(1, "1100"), (2, "1000.01")] {
        let rows: Vec<Row> = (0..72)
            .map(|n| full(n, if n % 2 == 0 { "1000" } else { upper }).item(item))
            .collect();
        screen.seed(&rows);
    }
    assert_eq!(screen.usual(1, 71)[0], "1050.00");
    assert_eq!(screen.usual(2, 71)[0], "1000.01");
}

#[test]
fn usual_range_interpolates_the_25th_percentile() {
    // TD-U2: 18 at 1000.00 and 54 at 1004.00: position 17.75 is 1003.00.
    let screen = Screen::worked("quartile");
    let rows: Vec<Row> = (0..72)
        .map(|n| full(n, if n < 18 { 1000 } else { 1004 }))
        .collect();
    screen.seed(&rows);
    assert_eq!(screen.usual(1, 71), ["1004.00", "1003.00", "1004.00", "72"]);
}

#[test]
fn usual_price_leaves_out_a_partial_fill_latest_hour() {
    // TD-P: position 36.5 of the other 74, between 1050.00 and 1100.00.
    let screen = Screen::worked("partial-latest");
    screen.seed(&td_u()).listed(full(74, 0), &[(900, 600)]);
    assert_eq!(screen.usual(1, 74), ["1075.00", "1000.00", "1100.00", "74"]);
}

// ------------------------------------------------------------- opportunities

#[test]
fn opportunity_at_the_buy_line_is_listed_and_a_hundredth_over_it_is_not() {
    buy_line_boundary(&Screen::shipped("buy-line"));
}

#[test]
fn an_opportunitys_columns_are_the_worked_ones() {
    // TD-U. Below the usual price 1000 + 1500 + 500 units, the 700 at it not
    // among them, nor the hour before's.
    let screen = td_u_screen("columns");
    screen.levels(1, 73, &[(1000, 1000, 1)]);
    screen.vendor_pays(1, "Flask", 0);
    assert_eq!(
        screen.only(
            "item, name, epoch_ms(hour), fill_price, fill_units, default_n, usual_price, \
             usual_p25, usual_p75, buy_line, margin_per_unit, margin, dip_hours, \
             hours_compared, opportunity_kind"
        ),
        [
            "1",
            "Flask",
            &((BASE + 74) * 3_600_000).to_string(),
            "945.00",
            "1000",
            "1000",
            "1050.00",
            "1000.00",
            "1100.00",
            "945.00",
            "52.50",
            "52500.00",
            "1",
            "75",
            "one-off",
        ]
    );
    close(screen.number("below_range"), 0.55);
    close(screen.number("volatility"), 100.0 / 1050.0);
    close(screen.number("hourly_sales_units"), 1000.0);
    close(screen.number("hourly_sales_copper"), 1_050_000.0);
    close(screen.number("resell_hours"), 3.0);
}

#[test]
fn opportunity_is_screened_at_a_latest_hour_after_a_gap() {
    // TD-U with one hour missed on each side of its median, which stays.
    let screen = td_u_screen("latest-after-gap");
    for missed in [35, 73] {
        screen.execute(&format!(
            "DELETE FROM gold.item_hour WHERE hour = {}; \
             UPDATE gold.item_hour SET span = 2 WHERE hour = {};",
            at(missed),
            at(missed + 1)
        ));
    }
    assert_eq!(
        screen.only("item, usual_price, hours_compared"),
        ["1", "1050.00", "73"]
    );
}

#[test]
fn opportunity_has_the_data_dictionarys_names_and_types() {
    let screen = Screen::shipped("types");
    let shape = |view: &str| -> String {
        screen
            .columns(
                "column_name, column_type",
                &format!("(DESCRIBE SELECT * FROM {view})"),
            )
            .iter()
            .map(|c| c.join(" "))
            .collect::<Vec<_>>()
            .join("; ")
    };
    assert_eq!(
        shape("opportunity"),
        "item UINTEGER; name VARCHAR; hour TIMESTAMP WITH TIME ZONE; \
         fill_price DECIMAL(18,2); fill_units UBIGINT; default_n UINTEGER; \
         usual_price DECIMAL(18,2); usual_p25 DECIMAL(18,2); usual_p75 DECIMAL(18,2); \
         buy_line DECIMAL(18,2); margin_per_unit DECIMAL(18,2); margin DECIMAL(38,2); \
         below_range DOUBLE; volatility DOUBLE; hourly_sales_units DOUBLE; \
         hourly_sales_copper DOUBLE; resell_hours DOUBLE; dip_hours UINTEGER; \
         hours_compared UINTEGER; opportunity_kind VARCHAR"
    );
    // No column names a listing: a price level is all there is.
    assert_eq!(
        shape("below_vendor"),
        "item UINTEGER; name VARCHAR; hour TIMESTAMP WITH TIME ZONE; \
         vendor_sell_price UBIGINT; unit_price UBIGINT; units UINTEGER; listings UINTEGER; \
         profit UBIGINT"
    );
    assert_eq!(
        shape("below_vendor_often"),
        "item UINTEGER; name VARCHAR; vendor_sell_price UBIGINT; \
         hours_below_vendor UINTEGER; units_below_vendor UBIGINT"
    );
}

#[test]
fn buy_line_and_margins_are_rounded_once_from_the_unrounded_usual_price() {
    // TD-U2: the median of 900.00, 36 at 1000.00 and 37 at 1000.01 is
    // 1000.005. From it the line is 900.0045 and the margin 950.00475 - 900,
    // times 1000 units; from 1000.01 they would be 900.01, 50.01 and 50009.50.
    let screen = Screen::worked("rounded-once");
    let rows: Vec<Row> = (0..73)
        .map(|n| full(n, if n < 36 { "1000" } else { "1000.01" }))
        .collect();
    screen.seed(&rows).listed(full(73, 0), &[(900, 1000)]);
    assert_eq!(
        screen.only("usual_price, buy_line, margin_per_unit, margin"),
        ["1000.01", "900.00", "50.00", "50004.75"]
    );
}

#[test]
fn an_absurd_price_leaves_the_other_opportunities_shown() {
    // Item 2 was listed at 10^15 copper, 10,000 times the most gold a
    // character holds, and 4 billion of it sold each hour.
    let screen = Screen::worked("absurd");
    let absurd: i64 = 1_000_000_000_000_000;
    let sold = 4_000_000_000;
    screen.seed(&steady(1, 73, 74, 1000));
    screen.listed(full(74, 0), &[(500, 1000)]);
    let rows: Vec<Row> = (0..74).map(|n| full(n, absurd).item(2).of(sold)).collect();
    screen.seed(&rows);
    screen.listed(full(74, 0).item(2).of(sold), &[(500, 4_000_000_000)]);
    assert_eq!(
        screen.columns("item, margin", "opportunity"),
        [["2", "3799999999998000000000000.00"], ["1", "450000.00"]]
    );
    let copper = &screen.columns("hourly_sales_copper", "opportunity WHERE item = 2")[0][0];
    close(copper.parse().unwrap(), 4e24);
}

#[test]
fn macros_read_their_arguments_in_the_callers_scope() {
    // With no qualifier, and under aliases the macros use inside.
    let screen = Screen::worked("scope");
    screen.execute("CREATE OR REPLACE TEMP MACRO least_usual_price_hours() AS 3;");
    for (item, price, sold) in [(1, 1000, 4), (2, 2000, 1)] {
        let rows: Vec<Row> = (0..4)
            .map(|n| full(n, price).item(item).of(3).sold(sold))
            .collect();
        screen.seed(&rows);
        screen.listed(full(4, 0).item(item).of(3).sold(sold), &[(100, 3)]);
    }
    for alias in [
        "", "moved", "flow", "hist", "fills", "usual", "found", "counted",
    ] {
        let of = |column: &str| {
            if alias.is_empty() {
                column.to_owned()
            } else {
                format!("{alias}.{column}")
            }
        };
        let (item, hour) = (of("item"), of("hour"));
        assert_eq!(
            screen.ask(&format!(
                "SELECT CAST({item} AS VARCHAR), \
                 CAST(usual_price({item}, {hour})['price'] AS VARCHAR), \
                 CAST(dip_hours({item}, {hour})['hours'] AS VARCHAR), \
                 CAST((SELECT max(hours) FROM depth_ladder({item}, {hour})) AS VARCHAR) \
                 FROM gold.item_hour {alias} WHERE {hour} = latest_hour() ORDER BY {item}"
            )),
            // 3 units at 4 an hour, and at 1 an hour.
            [["1", "1000.00", "1", "0.75"], ["2", "2000.00", "1", "3.0"]],
            "{alias}"
        );
    }
}

#[test]
fn fill_equal_to_the_held_buy_line_qualifies() {
    // D3.7: a usual price of 1049.95 has the line 944.955, held as 944.96.
    for (fill, listed) in [("944.96", true), ("944.97", false)] {
        let screen = Screen::worked("held-line");
        let mut rows = steady(1, 73, 74, 0);
        for row in &mut rows {
            row.fill = Some("1049.95".to_owned());
        }
        rows.push(full(74, fill));
        screen.seed(&rows);
        assert_eq!(screen.usual(1, 74)[0], "1049.95");
        assert_eq!(!screen.screened().is_empty(), listed, "{fill}");
    }
}

#[test]
fn item_without_a_usual_price_is_not_screened() {
    // 71 counting hours, then the same with the 72nd.
    for (hours, listed) in [(71, false), (72, true)] {
        let screen = Screen::worked("no-usual");
        screen.seed(&steady(1, hours - 2, hours - 1, 2000));
        screen.listed(full(hours - 1, 0), &[(100, 1000)]);
        assert_eq!(!screen.screened().is_empty(), listed, "{hours} hours");
    }
}

#[test]
fn item_with_nothing_listed_or_a_fill_over_the_usual_price_is_not_screened() {
    let screen = Screen::worked("not-screened");
    for item in 1..=2 {
        screen.seed(&steady(item, 79, 80, 2000));
    }
    screen.seed(&[full(80, 0).sold_out(), full(80, 2500).item(2)]);
    assert!(screen.has_usual(1, 80) && screen.has_usual(2, 80));
    assert_eq!(screen.screened(), Vec::<String>::new());
}

#[test]
fn high_volume_at_exactly_the_least_gold_per_hour_and_not_one_copper_under() {
    high_volume_boundary(&Screen::shipped("high-volume"));
}

#[test]
fn high_volume_compares_with_the_held_usual_price() {
    // The median 9999.995 is held as 10000.00, and 100 sold an hour make
    // 1,000,000 of it, not the 999,999.5 of the unrounded one.
    let screen = Screen::worked("held-volume");
    let rows: Vec<Row> = (0..73)
        .map(|n| full(n, if n < 36 { "9999.99" } else { "10000" }).of(100))
        .collect();
    screen
        .seed(&rows)
        .listed(full(73, 0).of(100), &[(8000, 100)]);
    assert_eq!(screen.only("usual_price"), ["10000.00"]);
}

#[test]
fn item_with_no_sales_is_never_high_volume() {
    let screen = Screen::worked("no-sales");
    let rows: Vec<Row> = steady(1, 79, 80, 2000)
        .into_iter()
        .map(|r| r.sold(0))
        .collect();
    screen
        .seed(&rows)
        .listed(full(80, 0).sold(0), &[(100, 1000)]);
    assert!(screen.has_usual(1, 80));
    assert_eq!(screen.screened(), Vec::<String>::new());
}

#[test]
fn hourly_sales_mean_leaves_out_hours_after_a_gap_and_counts_missing_rows_as_zero() {
    // TD-H2: the turnover window is hours 77 to 100. Hour 77 has no span and
    // no flows, as the first hour collected; hour 80 has span 2 and sold
    // 48000; item 1 has no row in hour 90, which item 2 holds. So 21
    // hours of 1000 over 22 hours.
    let screen = Screen::worked("mean");
    let mut rows = steady(1, 99, 100, 2000);
    rows[77].span = None;
    rows[80] = full(80, 2000).sold(48_000).span(Some(2));
    // Outside the window, and not counted.
    rows[76].sold = 1_000_000;
    rows.remove(90);
    rows.push(full(90, 5).item(2));
    screen.seed(&rows).listed(full(100, 0), &[(100, 1000)]);
    close(screen.number("hourly_sales_units"), 21_000.0 / 22.0);
    close(
        screen.number("hourly_sales_copper"),
        21_000.0 * 2000.0 / 22.0,
    );
}

#[test]
fn partial_fill_at_the_latest_hour_is_screened_with_margin_on_its_units() {
    // TD-P: 1075.00 less 5% is 1021.25, less 900.00 is 121.25, for 600 units.
    let screen = Screen::worked("partial-margin");
    screen.seed(&td_u()).listed(full(74, 0), &[(900, 600)]);
    assert_eq!(
        screen.only(
            "fill_units, default_n, buy_line, margin_per_unit, margin, dip_hours, \
             hours_compared, opportunity_kind"
        ),
        [
            "600", "1000", "967.50", "121.25", "72750.00", "1", "75", "one-off"
        ]
    );
}

#[test]
fn opportunities_are_ranked_by_margin_then_item_id() {
    // The usual price is 2000.00, so a unit is sold for 1900.00: margins of
    // 100, 200 and 900 a unit over 1000 units, items 20 and 7 level.
    let screen = Screen::worked("ranked");
    assert_eq!(screen.screened(), Vec::<String>::new());
    for (item, fill) in [(3, 1700), (20, 1800), (7, 1800), (50, 1000)] {
        screen.seed(&steady(item, 79, 80, 2000));
        screen.listed(full(80, 0).item(item), &[(fill, 1000)]);
    }
    assert_eq!(screen.screened(), ["50", "3", "7", "20"]);
}

#[test]
fn opportunity_shows_the_items_name_or_its_id_until_there_is_one() {
    let screen = td_u_screen("name");
    assert_eq!(screen.only("name"), ["1"]);
    screen.vendor_pays(1, "Flask", 0);
    assert_eq!(screen.only("name"), ["Flask"]);
}

// ----------------------------------------------------------- the risk columns

#[test]
fn below_range_is_zero_at_the_25th_percentile_and_negative_inside_the_range() {
    // TD-R: 50 cheap hours, 50 at 1000.00, 40 dear ones and the latest at
    // 800.00. Usual price 1000.00 and buy line 900.00.
    let below_range = |cheap: &str, dear: i64| {
        let screen = Screen::worked("range");
        let rows: Vec<Row> = (0..140)
            .map(|n| match n {
                0..50 => full(n, cheap),
                50..100 => full(n, 1000),
                _ => full(n, dear),
            })
            .collect();
        screen.seed(&rows).listed(full(140, 0), &[(800, 1000)]);
        assert_eq!(screen.only("usual_price"), ["1000.00"]);
        screen.number("below_range")
    };
    // The 25th percentile is the cheap hours' price: at the fill price, and
    // 100 under it, of a range 400 and 500 wide (to 1200.00).
    close(below_range("800", 1200), 0.0);
    close(below_range("700", 1200), -100.0 / 500.0);
}

#[test]
fn below_range_is_null_where_the_range_has_no_width() {
    let screen = Screen::worked("no-width");
    screen
        .seed(&steady(1, 79, 80, 2000))
        .listed(full(80, 0), &[(1000, 1000)]);
    assert_eq!(screen.only("below_range"), ["-"]);
    close(screen.number("volatility"), 0.0);
}

#[test]
fn resell_hours_count_units_past_the_depth_ladder_cut_off() {
    // TD-U3: 1000 at the fill price and 200,000 at 1049, 201 hours of sales.
    let screen = Screen::worked("deep");
    screen
        .seed(&td_u())
        .listed(full(74, 0), &[(945, 1000), (1049, 200_000), (1050, 9)]);
    close(screen.number("resell_hours"), 201.0);
}

// --------------------------------------------------------- dip hours and kind

#[test]
fn kind_is_lasting_at_exactly_the_lasting_dip_share_and_one_off_just_under() {
    dip_share_boundary(&Screen::shipped("dip-share"));
}

#[test]
fn dip_hours_count_an_hour_at_the_buy_line_and_none_a_hundredth_over() {
    // TD-K: of 10 dips one becomes 945.00, the line, and then 945.01.
    for (fill, dips) in [("945", "10"), ("945.01", "9")] {
        let screen = Screen::worked("dip-line");
        let mut rows = dip_rows(&screen, 1, 100, 10);
        rows[95].fill = Some(fill.to_owned());
        screen.seed(&rows);
        assert_eq!(screen.usual(1, 99)[0], "1050.00");
        assert_eq!(screen.dips(1, 99), [dips, "100"], "{fill}");
    }
}

#[test]
fn dip_hours_use_todays_buy_line_not_each_hours_own() {
    // TD-K2: 99 hours at `block` end a window before the latest hour, so that
    // they are in the first compared hour's own window and not in today's.
    // (a) At 1300.00 that hour, 1000.00, is under its own line of 1170.00 and
    // over today's 945.00. (b) At 800.00 it, 940.00, is over its own line of
    // 720.00 and under today's.
    for (block, first, dips) in [(1300, 1000, "10"), (800, 940, "11")] {
        let screen = Screen::worked("todays-line");
        let mut rows = dip_rows(&screen, 1, 100, 10);
        // The 1000.00 hours sit before the dips; the first compared hour takes
        // one of their places.
        let swapped = rows[60].fill.clone();
        assert_eq!(swapped.as_deref(), Some("1000"));
        rows[60].fill = rows[0].fill.clone();
        rows[0].fill = Some(first.to_string());
        rows[0].span = Some(237);
        rows.extend((-335..-236).map(|n| full(n, block)));
        screen.seed(&rows);
        assert_eq!(
            screen.usual(1, 0),
            [
                format!("{block}.00"),
                format!("{block}.00"),
                format!("{block}.00"),
                "100".to_owned()
            ]
        );
        assert_eq!(
            screen.usual(1, 99),
            ["1050.00", "1000.00", "1100.00", "100"]
        );
        assert_eq!(screen.dips(1, 99), [dips, "100"]);
        assert_eq!(screen.only("opportunity_kind"), ["lasting"]);
    }
}

#[test]
fn sell_outs_missing_rows_and_partial_fills_are_in_neither_count() {
    let screen = Screen::worked("neither");
    screen.seed(&dip_rows(&screen, 1, 100, 10));
    let mut rows: Vec<Row> = (-10..0).map(|n| full(n, 0).sold_out()).collect();
    rows.extend((-20..-10).map(|n| full(n, 5).covering(600)));
    rows.extend((-30..-20).map(|n| full(n, 5).item(2)));
    screen.seed(&rows);
    assert_eq!(screen.dips(1, 99), ["10", "100"]);
}

#[test]
fn a_partial_fill_latest_hour_over_the_line_is_compared_and_is_no_dip() {
    // It has a fill price, so it is compared; at 990.00 it is over the line
    // of 967.50.
    let screen = Screen::worked("partial-over");
    screen.seed(&td_u()).listed(full(74, 0), &[(990, 600)]);
    assert_eq!(screen.dips(1, 74), ["0", "75"]);
}

#[test]
fn dip_hours_are_null_without_a_usual_price() {
    let screen = Screen::worked("no-dips");
    screen.seed(&steady(1, 70, 71, 1000));
    assert_eq!(screen.dips(1, 70), ["-", "-"]);
}

// ----------------------------------------------------- below the vendor price

#[test]
fn below_vendor_lists_each_price_level_under_the_vendor_sell_price_by_profit() {
    // TD-V: levels under 500 of two items, three of them with the profit 300;
    // an item a vendor pays nothing for, and one with no reference row. Hour 0
    // is not the latest.
    let screen = Screen::worked("vendor-now");
    for item in [1001, 1002, 1003, 1004] {
        screen.seed(&[full(0, 1).item(item), full(1, 1).item(item)]);
        screen.levels(item, 0, &[(1, 50, 1)]);
    }
    screen
        .vendor_pays(1001, "V", 500)
        .vendor_pays(1002, "W", 500)
        .vendor_pays(1003, "Z", 0)
        .levels(1002, 1, &[(200, 1, 1)])
        .levels(
            1001,
            1,
            &[
                (600, 1, 1),
                (500, 5, 1),
                (499, 2, 1),
                (450, 6, 3),
                (400, 3, 2),
            ],
        )
        .levels(1003, 1, &[(1, 5, 1)])
        .levels(1004, 1, &[(1, 5, 1)]);
    assert_eq!(
        screen.columns(
            "name, vendor_sell_price, unit_price, units, listings, profit",
            "below_vendor"
        ),
        [
            ["V", "500", "400", "3", "2", "300"],
            ["V", "500", "450", "6", "3", "300"],
            ["W", "500", "200", "1", "1", "300"],
            ["V", "500", "499", "2", "1", "2"],
        ]
    );
    // None of them is high-volume or has a usual price.
    assert_eq!(screen.screened(), Vec::<String>::new());
    assert!(!screen.has_usual(1001, 1));
}

#[test]
fn below_vendor_often_counts_the_hours_and_their_units_and_ranks_by_hours() {
    // TD-V2: the hour a window before the latest is out of the window, and
    // the first hour of the window in it.
    let screen = Screen::shipped("vendor-often");
    let last = screen.window();
    // Another item holds every hour.
    screen.seed(&steady(9, last, last + 1, 5));
    let row = |row: Row, levels: &[(u64, u32, u32)]| {
        let (item, n) = (row.item, row.n);
        screen.seed(&[row.lowest(levels.first().map(|l| l.0))]);
        screen.levels(item, n, levels);
    };
    let hour = |item: u32, n: i64, levels: &[(u64, u32, u32)]| row(full(n, 1).item(item), levels);
    hour(1, 0, &[(400, 9, 1)]);
    // Every hour held counts: the first collected, one after a gap and one
    // with fewer units listed than its default N.
    row(
        full(1, 1).span(None),
        &[(400, 3, 1), (450, 2, 1), (500, 70, 1)],
    );
    row(full(2, 1).span(Some(2)), &[(400, 5, 1), (600, 70, 1)]);
    hour(1, 3, &[(500, 70, 1)]);
    screen.seed(&[full(4, 0).sold_out()]);
    row(full(last, 1).covering(3), &[(400, 3, 1)]);
    for n in 1..6 {
        hour(5, n, &[(1, 1, 1)]);
        hour(6, n, &[(1, 1, 1)]);
        hour(7, n, &[(1, 1, 1)]);
    }
    for n in 1..4 {
        hour(3, n, &[(100, 2, 1)]);
        hour(2, n, &[(999, 2, 1)]);
    }
    screen
        .vendor_pays(1, "V", 500)
        .vendor_pays(2, "X", 500)
        .vendor_pays(3, "Y", 500)
        .vendor_pays(5, "M", 500)
        .vendor_pays(6, "Z", 0);
    assert_eq!(
        screen.columns(
            "name, vendor_sell_price, hours_below_vendor, units_below_vendor",
            "below_vendor_often"
        ),
        [
            ["M", "500", "5", "5"],
            ["V", "500", "3", "13"],
            ["Y", "500", "3", "6"],
        ]
    );
}

// --------------------------------------------------------------- the settings

#[test]
fn screen_reads_each_setting_from_its_macro() {
    // S23: at a least of 3 hours and a dip share of 50%, three hours give a
    // usual price, and one dip of them is one-off where two are lasting.
    let settings = [
        ("least_usual_price_hours", "3"),
        ("lasting_dip_share", "0.50"),
    ];
    for (second, kind) in [(2000, "one-off"), (1000, "lasting")] {
        let screen = Screen::with("macros", &[&WORKED[..], &settings[..]].concat());
        screen
            .seed(&[full(0, 2000), full(1, 2000), full(2, 2000), full(3, second)])
            .listed(full(4, 0), &[(1000, 1000)]);
        if second == 1000 {
            screen.execute(&format!(
                "DELETE FROM gold.item_hour WHERE hour < {}",
                at(1)
            ));
        }
        assert_eq!(screen.only("opportunity_kind"), [kind]);
    }
}

#[test]
fn boundary_datasets_follow_the_settings_macros() {
    let settings = [
        ("usual_price_window_hours", "150"),
        ("least_usual_price_hours", "20"),
        ("auction_cut", "0.10"),
        ("least_margin", "0.20"),
        ("least_gold_per_hour", "500000"),
        ("lasting_dip_share", "0.25"),
        ("turnover_window_hours", "6"),
    ];
    least_hours_boundary(&Screen::with("follow-least", &settings));
    buy_line_boundary(&Screen::with("follow-line", &settings));
    high_volume_boundary(&Screen::with("follow-volume", &settings));
    dip_share_boundary(&Screen::with("follow-share", &settings));
}
