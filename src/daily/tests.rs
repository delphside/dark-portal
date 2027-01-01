//! `dp daily` over lakes constructed hour by hour (a plain DuckDB file stands in
//! for DuckLake, as everywhere), a stub bucket and a stubbed Blizzard, with
//! time injected. The conditions are the test design's: P9, D27 and O32 for
//! the close, DX and D29 for the exits, K1 to K4 and D24, D25 for the keeps and
//! the bucket, BK and O57 for the backup.
//!
//! The days closed are 2026-11-20 and after, so an hour `h(n)` is the n-th hour
//! of 2026-11-20 and `NOW` is the first `dp daily` after it.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use duckdb::Connection;
use wiremock::matchers::{header, method, path, path_regex, query_param};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::collect::clock::FakeClock;
use crate::collect::failure::io_failure;
use crate::collect::lock;
use crate::collect::snapshot::{quoted, timestamp};
use crate::collect::test_support::{SECRET, Stub, TOKEN};
use crate::collect::window::window_end;
use crate::config::Secret;
use crate::error::{Severity, exit_status};
use crate::settings::collection::HTTP_TIMEOUT_SNAPSHOT;
use crate::settings::scheduling::LOCK_WAIT;
use crate::settings::scheduling::{
    DAILY_AFTER_CLOSE_ALLOWANCE, DAILY_RETRY_INTERVAL, DAILY_RUN_TIME_LIMIT, DAY_CLOSE_BOUND,
    TEMPORARY_FILE_MARGIN,
};
use crate::test_support::{files_holding, logging};
use crate::transform::MARKET;
use crate::transform::test_support::{World, h, item_file, l};
use crate::types::Hour;
use chrono::Duration as ChronoDuration;

/// The first `dp daily` after 2026-11-20.
const NOW: &str = "2026-11-21T00:50:00Z";

fn code(report: &Report) -> u8 {
    exit_status(report).code()
}

// ------------------------------------------------------------------- seeding

/// One item's row in an hour: its price levels (the first is the lowest) and
/// its flows (posted, sold floor, sold estimate), none for the first hour.
struct Row {
    item: u32,
    levels: Vec<(u64, u32)>,
    flows: Option<[u64; 3]>,
}

fn listed(item: u32, levels: &[(u64, u32)], flows: Option<[u64; 3]>) -> Row {
    Row {
        item,
        levels: levels.to_vec(),
        flows,
    }
}

/// An item with a row in the hour and nothing listed.
fn unlisted(item: u32, flows: Option<[u64; 3]>) -> Row {
    listed(item, &[], flows)
}

fn at(n: i64) -> String {
    timestamp(h(n).start().unwrap())
}

/// Seeds hour `n` as processed, with its gold rows.
fn hour(lake: &Lake, n: i64, span: Option<u16>, rows: &[Row]) {
    let market = quoted(MARKET.as_str());
    let mut sql = format!(
        "INSERT INTO meta.processed VALUES ({market}, {}, 'seeded', {}, {});",
        at(n),
        span.map_or("NULL".to_owned(), |s| s.to_string()),
        at(n)
    );
    for row in rows {
        let flow = |i: usize| row.flows.map_or("NULL".to_owned(), |f| f[i].to_string());
        let units: u32 = row.levels.iter().map(|(_, units)| units).sum();
        sql.push_str(&format!(
            "INSERT INTO gold.item_hour VALUES ({}, {}, {}, {units}, {}, {}, {}, {}, {}, {}, {});",
            row.item,
            at(n),
            row.levels
                .first()
                .map_or("NULL".to_owned(), |(price, _)| price.to_string()),
            row.levels.len(),
            flow(0),
            flow(1),
            flow(2),
            row.flows.map_or("NULL", |_| "0"),
            row.flows.map_or("NULL", |_| "0"),
            span.map_or("NULL".to_owned(), |s| s.to_string()),
        ));
        for (price, units) in &row.levels {
            sql.push_str(&format!(
                "INSERT INTO gold.price_level_hour VALUES ({}, {}, {price}, {units}, 1);",
                row.item,
                at(n)
            ));
        }
    }
    lake.execute(&sql, "seeding an hour").unwrap();
}

/// Records hour `n` as a gap.
fn gap(lake: &Lake, n: i64) {
    lake.execute(
        &format!(
            "INSERT INTO meta.gap VALUES ({}, {}, {});",
            quoted(MARKET.as_str()),
            at(n),
            at(n)
        ),
        "seeding a gap",
    )
    .unwrap();
}

/// Item 1 at a flat price, selling 1 an hour, in each hour of `hours`; the
/// first of them, if `first`, is the first hour collected.
fn flat(lake: &Lake, hours: std::ops::Range<i64>, first: bool) {
    for n in hours.clone() {
        let opening = first && n == hours.start;
        hour(
            lake,
            n,
            if opening { None } else { Some(1) },
            &[listed(1, &[(100, 5)], (!opening).then_some([1, 0, 1]))],
        );
    }
}

/// A world whose gold holds 2026-11-20 whole: closable at `NOW`.
fn world(name: &str) -> World {
    let w = World::new(name);
    {
        let lake = w.open();
        flat(&lake, 0..24, true);
    }
    w
}

// ------------------------------------------------------------------ running

fn nowhere() -> Endpoints {
    Endpoints {
        oauth: "http://127.0.0.1:1".to_owned(),
        api: "http://127.0.0.1:1".to_owned(),
    }
}

fn go_clock(w: &World, clock: &FakeClock, transport: Option<&dyn Transport>) -> Report {
    run_with(&w.config, clock, nowhere(), &w.backend(), transport)
}

fn go_at(w: &World, now: &str, transport: Option<&dyn Transport>) -> Report {
    go_clock(w, &FakeClock::at(now), transport)
}

fn go(w: &World) -> Report {
    go_at(w, NOW, None)
}

/// A run from `clock` whose close takes `delay` of it: the way a test has the
/// deadline come while the steps after the close are still to run.
fn go_slow(
    w: &World,
    clock: &FakeClock,
    endpoints: Endpoints,
    transport: Option<&dyn Transport>,
    delay: Duration,
) -> Report {
    run_hooked(
        &w.config,
        clock,
        endpoints,
        &w.backend(),
        transport,
        &|| {
            clock.sleep(delay);
            Ok(())
        },
        &export::publish,
    )
}

fn hooked(w: &World, before_commit: &dyn Fn() -> Result<(), Failure>) -> Report {
    run_hooked(
        &w.config,
        &FakeClock::at(NOW),
        nowhere(),
        &w.backend(),
        None,
        before_commit,
        &export::publish,
    )
}

/// An `item_day` row as text: item, day, lowest, median, default N, posted,
/// floor, estimate, hours held.
type DayRow = (
    u32,
    String,
    Option<u64>,
    Option<String>,
    u32,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    u8,
);

fn day_rows(w: &World) -> Vec<DayRow> {
    let lake = w.open();
    let mut statement = lake
        .connection()
        .prepare(
            "SELECT item, CAST(day AS VARCHAR), lowest, CAST(median_fill_price AS VARCHAR), \
             default_n, posted_units, sold_floor_units, sold_estimate_units, hours_held \
             FROM gold.item_day ORDER BY day, item",
        )
        .unwrap();
    statement
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn only_day(rows: Vec<DayRow>, day: &str) -> Vec<DayRow> {
    rows.into_iter().filter(|r| r.1 == day).collect()
}

fn count(w: &World, sql: &str) -> i64 {
    w.open()
        .connection()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

// ------------------------------------------------------------ a stub bucket

/// How a bucket refuses an object.
type Refusal = Box<dyn Fn() -> Failure>;

/// A bucket that keeps what is put in it, and refuses what it is told to.
#[derive(Default)]
struct Bucket {
    held: RefCell<Vec<(String, Vec<u8>)>>,
    refuse: RefCell<Vec<(&'static str, Refusal)>>,
    /// Objects (by part of the name) answered with a blip that is asked again,
    /// how many more times, and the `Retry-After` given.
    busy: RefCell<Vec<(&'static str, u32, Option<Duration>)>>,
    /// Every attempt, by object.
    attempts: RefCell<Vec<String>>,
    /// The clock each attempt moves on, and by how much.
    takes: RefCell<Option<(std::rc::Rc<FakeClock>, Duration)>>,
}

impl Bucket {
    fn objects(&self) -> Vec<String> {
        self.held.borrow().iter().map(|(o, _)| o.clone()).collect()
    }

    fn refusing(&self, object: &'static str, error_type: ErrorType) {
        self.refusing_with(object, move || {
            Failure::stop(error_type, "BUCKET_REFUSED", "Refused.")
        });
    }

    fn refusing_with(&self, object: &'static str, failure: impl Fn() -> Failure + 'static) {
        self.refuse.borrow_mut().push((object, Box::new(failure)));
    }

    fn busy(&self, object: &'static str, times: u32, after: Option<Duration>) {
        self.busy.borrow_mut().push((object, times, after));
    }

    fn taking(&self, clock: &std::rc::Rc<FakeClock>, each: Duration) {
        *self.takes.borrow_mut() = Some((clock.clone(), each));
    }

    fn accepting(&self) {
        self.refuse.borrow_mut().clear();
        self.busy.borrow_mut().clear();
    }

    fn forget(&self) {
        self.held.borrow_mut().clear();
        self.attempts.borrow_mut().clear();
    }
}

impl Transport for Bucket {
    fn put(&self, object: &str, file: &Path) -> Result<(), Failure> {
        self.attempts.borrow_mut().push(object.to_owned());
        if let Some((clock, each)) = &*self.takes.borrow() {
            clock.sleep(*each);
        }
        if let Some((_, failure)) = self
            .refuse
            .borrow()
            .iter()
            .find(|(part, _)| object.contains(part))
        {
            return Err(failure());
        }
        for (part, times, after) in self.busy.borrow_mut().iter_mut() {
            if object.contains(*part) && *times > 0 {
                *times -= 1;
                return Err(Failure::blip("BUCKET_BUSY", "Busy.", *after));
            }
        }
        self.held
            .borrow_mut()
            .push((object.to_owned(), fs::read(file).unwrap()));
        Ok(())
    }
}

/// The world has a bucket.
fn with_bucket(w: &mut World) {
    w.config.bucket = Some("bucket".to_owned());
    w.config.bucket_access = Some(Secret::new("https://bucket.invalid/p/secret-token/o/"));
}

fn host_file(w: &World, relative: &str, bytes: &[u8]) -> PathBuf {
    let file = w.config.data_dir.join(relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, bytes).unwrap();
    file
}

const OLD_SNAPSHOT: &str = "bronze/commodities/eu/2026-11-13T23.parquet";
const KEPT_SNAPSHOT: &str = "bronze/commodities/eu/2026-11-20T10.parquet";

// ==================================================================== close

#[test]
fn daily_close_takes_the_lowest_hour_and_median_fill_price_at_midnights_default_n() {
    // P9, O32, D27.1, D19.6: day 2026-11-20, 24 hours held, with default N
    // 7 at 00:00 (the median of 7, 7 and 3 over the hours held with span 1
    // up to it). An hour's fill price at 7 of levels p and p + 10, 5 units
    // each, is p + 20/7 = p + 2.86; 95 once, 104 eleven times and 106 twelve:
    // the middle two of 24 are 106.86 and 108.86.
    let w = World::new("daily-median");
    {
        let lake = w.open();
        hour(&lake, -3, None, &[listed(1, &[(200, 5)], None)]);
        for n in [-2, -1] {
            hour(
                &lake,
                n,
                Some(1),
                &[listed(1, &[(200, 5)], Some([0, 0, 7]))],
            );
        }
        for n in 0..24 {
            let p = match n {
                5 => 95,
                0..12 => 104,
                _ => 106,
            };
            let mut rows = vec![listed(1, &[(p, 5), (p + 10, 5)], Some([2, 1, 3]))];
            if n < 3 {
                rows.push(listed(2, &[(50, 1)], Some([1, 0, 0])));
            }
            hour(&lake, n, Some(1), &rows);
        }
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    let day = only_day(day_rows(&w), "2026-11-20");
    assert_eq!(
        day,
        [
            (
                1,
                "2026-11-20".to_owned(),
                Some(95),
                Some("107.86".to_owned()),
                7,
                Some(48),
                Some(24),
                Some(72),
                24
            ),
            // Item 2 is listed in 3 hours: its own lowest, median and sums,
            // and the day's hours held, which are not the item's.
            (
                2,
                "2026-11-20".to_owned(),
                Some(50),
                Some("50.00".to_owned()),
                1,
                Some(3),
                Some(0),
                Some(0),
                24
            ),
        ]
    );
}

#[test]
fn a_median_of_two_is_held_to_two_decimals_rounded_half_up() {
    // P9, D19.7: with default N 200, 199 units at 2 and one at 3 cost 401, which
    // is 2.005 a unit and a fill price of 2.01; 197 at 2 and 3 at 3 cost 403,
    // 2.015, which is 2.02. Half the day is one and half the other, so the
    // median's two middle values are 2.01 and 2.02, whose mean 2.015 is
    // 2.02.
    let w = World::new("daily-median-half");
    {
        let lake = w.open();
        hour(&lake, -3, None, &[listed(1, &[(2, 200)], None)]);
        for n in [-2, -1] {
            hour(
                &lake,
                n,
                Some(1),
                &[listed(1, &[(2, 200)], Some([0, 0, 200]))],
            );
        }
        for n in 0..24 {
            let levels = if n < 12 {
                [(2, 199), (3, 1)]
            } else {
                [(2, 197), (3, 3)]
            };
            hour(&lake, n, Some(1), &[listed(1, &levels, Some([0, 0, 200]))]);
        }
    }
    assert_eq!(code(&go(&w)), 0);
    let day = only_day(day_rows(&w), "2026-11-20");
    assert_eq!(day[0].4, 200);
    assert_eq!(day[0].3.as_deref(), Some("2.02"));
}

#[test]
fn daily_close_counts_the_hours_held() {
    // D27.2, TD-L: 03:00 and 04:00 were missed, so the day holds 22 hours, the
    // median is over those 22 and 05:00's flows, which hold three hours', all
    // count in the day.
    let w = World::new("daily-missed");
    {
        let lake = w.open();
        let held: Vec<i64> = (0..24).filter(|n| ![3, 4].contains(n)).collect();
        for (place, n) in held.iter().enumerate() {
            let price = if place < 11 { 100 } else { 110 };
            let (span, flows) = match n {
                0 => (None, None),
                5 => (Some(3), Some([3, 0, 3])),
                _ => (Some(1), Some([1, 0, 1])),
            };
            hour(&lake, *n, span, &[listed(1, &[(price, 5)], flows)]);
        }
        gap(&lake, 3);
        gap(&lake, 4);
    }
    assert_eq!(code(&go(&w)), 0);
    // Hours 1, 2 and 6 to 23 count 1 each, and 05:00 counts 3; 00:00 has none.
    assert_eq!(
        day_rows(&w),
        [(
            1,
            "2026-11-20".to_owned(),
            Some(100),
            Some("105.00".to_owned()),
            1,
            Some(2 + 18 + 3),
            Some(0),
            Some(2 + 18 + 3),
            22
        )]
    );
}

#[test]
fn daily_median_fill_price_skips_hours_with_nothing_listed() {
    // D27.7, O56: nothing listed from 06:00 to 08:00, so the median is over the
    // other 21 hours. Item 1 has 10 at 100 and 11 at 120, whose median is the
    // 11th, 120, where 0 for each of the three would give 100. Item 3 has 11 at
    // 100 and 10 at 120, whose median is 100, where counting the three as
    // something beyond the rest would give 120. An item with nothing listed in
    // any hour has no median and no lowest.
    let w = World::new("daily-unlisted");
    {
        let lake = w.open();
        for n in 0..24 {
            let flows = (n > 0).then_some([0, 0, 0]);
            let price = |split: i64, low: u64, high: u64| if n < split { low } else { high };
            let rows = if (6..9).contains(&n) {
                vec![unlisted(1, flows), unlisted(2, flows), unlisted(3, flows)]
            } else {
                vec![
                    listed(1, &[(price(13, 100, 120), 5)], flows),
                    unlisted(2, flows),
                    listed(3, &[(price(14, 100, 120), 5)], flows),
                ]
            };
            hour(&lake, n, (n > 0).then_some(1), &rows);
        }
    }
    assert_eq!(code(&go(&w)), 0);
    let rows = day_rows(&w);
    let seen: Vec<_> = rows
        .iter()
        .map(|r| (r.0, r.2, r.3.as_deref(), r.8))
        .collect();
    assert_eq!(
        seen,
        [
            (1, Some(100), Some("120.00"), 24),
            (2, None, None, 24),
            (3, Some(100), Some("100.00"), 24),
        ]
    );
}

#[test]
fn daily_flows_sum_the_hours_that_are_not_null() {
    // D27.6, D27.8, O58, TD-L: the first hour collected is 14:00, and its flows
    // are null. The hours before it are not the day's: the day closes on its
    // ten hours, summing 15:00 to 23:00, and where every hour's flow is null (an
    // item seen only at 14:00) the sum is null. Default N, with no hour held
    // before 00:00 and none at 14:00 with a span, is 1.
    let w = World::new("daily-first-day");
    {
        let lake = w.open();
        hour(
            &lake,
            14,
            None,
            &[listed(1, &[(100, 5)], None), listed(2, &[(50, 1)], None)],
        );
        for n in 15..24 {
            hour(
                &lake,
                n,
                Some(1),
                &[listed(1, &[(100, 5)], Some([2, 1, 3]))],
            );
        }
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(
        day_rows(&w),
        [
            (
                1,
                "2026-11-20".to_owned(),
                Some(100),
                Some("100.00".to_owned()),
                1,
                Some(18),
                Some(9),
                Some(27),
                10
            ),
            (
                2,
                "2026-11-20".to_owned(),
                Some(50),
                Some("50.00".to_owned()),
                1,
                None,
                None,
                None,
                10
            ),
        ]
    );
}

#[test]
fn first_day_closes_on_the_hours_from_the_first_snapshot() {
    // D27.8, O58: the day before the first full day holds only the hours from
    // the first snapshot, and closes as any day does, with the next.
    let w = World::new("daily-first-partial");
    {
        let lake = w.open();
        flat(&lake, -3..24, true);
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.metadata["days_closed"], "2026-11-19,2026-11-20");
    let partial = only_day(day_rows(&w), "2026-11-19");
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].8, 3);
}

/// The night 23:00 is not yet processed: `dp daily` at 00:50 against a world
/// with a bucket and an old host snapshot. Gives the world, the bucket and the
/// report.
fn day_before_not_closable(name: &str) -> (World, Bucket, Report) {
    let mut w = world(name);
    with_bucket(&mut w);
    let lake = w.open();
    lake.execute(
        &format!(
            "DELETE FROM meta.processed WHERE hour = {0}; DELETE FROM gold.item_hour WHERE hour = {0};",
            at(23)
        ),
        "taking 23:00 away",
    )
    .unwrap();
    drop(lake);
    host_file(&w, OLD_SNAPSHOT, b"old");
    let bucket = Bucket::default();
    let report = go_at(&w, NOW, Some(&bucket));
    (w, bucket, report)
}

#[test]
fn daily_exits_75_when_the_day_before_cannot_close() {
    // D27.3, D29.2, O52, O54: 23:00 is not yet processed, so `dp daily` at
    // 00:50 exits 75 and changes nothing: no day closed, no export, no push,
    // nothing deleted, and the lock is not left held.
    let (w, bucket, report) = day_before_not_closable("daily-not-closable");
    assert_eq!(code(&report), 75, "{report:?}");
    assert_eq!(report.reason, "DAY_NOT_CLOSABLE");
    assert_eq!(report.metadata["day"], "2026-11-20");
    assert!(day_rows(&w).is_empty());
    assert!(bucket.objects().is_empty());
    assert!(!export::export_dir(&w.config.data_dir).exists());
    assert!(w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert!(lock::acquire(&w.config.lock_file, Duration::ZERO, &FakeClock::at(NOW)).is_ok());
}

#[test]
fn day_closes_only_once_every_hour_is_processed_or_a_gap() {
    // D27.3, D27.4, D29.2, O52, O54, TD-L: once 23:00 is processed the next run
    // closes the day, which it would not before (the test above).
    let (w, bucket, report) = day_before_not_closable("daily-not-yet");
    assert_eq!(code(&report), 75, "{report:?}");
    assert!(day_rows(&w).is_empty());

    {
        let lake = w.open();
        hour(
            &lake,
            23,
            Some(1),
            &[listed(1, &[(100, 5)], Some([1, 0, 1]))],
        );
    }
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(day_rows(&w).len(), 1);
    assert!(!w.config.data_dir.join(OLD_SNAPSHOT).exists());
}

#[test]
fn a_gap_counts_as_an_hour_accounted_for() {
    // D27.2, O52: an hour recorded as a gap closes the day without it.
    let w = World::new("daily-gap-closes");
    {
        let lake = w.open();
        flat(&lake, 0..23, true);
        gap(&lake, 23);
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(day_rows(&w)[0].8, 23);
}

#[test]
fn daily_closes_every_closable_day_not_yet_closed() {
    // D27.5, S60, O52: the night 2026-11-20 is not closable, so is the next,
    // which closes it and the day after it in one run; a run after that closes
    // nothing again, and the closed days are not recomputed.
    let w = World::new("daily-two-days");
    {
        let lake = w.open();
        flat(&lake, 0..23, true);
    }
    let report = go_at(&w, "2026-11-21T00:50:00Z", None);
    assert_eq!(code(&report), 75, "{report:?}");
    {
        let lake = w.open();
        flat(&lake, 23..48, false);
    }
    let report = go_at(&w, "2026-11-22T00:50:00Z", None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.metadata["days_closed"], "2026-11-20,2026-11-21");
    let closed = day_rows(&w);
    assert_eq!(closed.len(), 2);
    // Each day it closed is recorded in `meta.day_closed`.
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM meta.day_closed WHERE CAST(day AS VARCHAR) IN ('2026-11-20', '2026-11-21')"
        ),
        2
    );

    // A day closed is closed: gold changing under it changes nothing.
    w.open()
        .execute("UPDATE gold.item_hour SET lowest = 1;", "changing gold")
        .unwrap();
    let report = go_at(&w, "2026-11-22T00:55:00Z", None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.metadata["days_closed"], "");
    assert_eq!(day_rows(&w), closed);
}

#[test]
fn daily_closes_a_backlog_one_day_to_a_statement_oldest_first() {
    // R1 of the backlog close: three closable days are closed by three runs of
    // `close.sql`, oldest first, each with that day alone in `closing_day`, so a
    // statement's memory is one day's whatever the backlog. R2:
    // all in the one transaction, so the run records all three.
    let w = World::new("daily-backlog");
    {
        let lake = w.open();
        flat(&lake, 0..72, true);
    }
    super::close::statements::take();
    let report = go_at(&w, "2026-11-23T00:50:00Z", None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(
        super::close::statements::take(),
        vec![
            vec!["2026-11-20".to_owned()],
            vec!["2026-11-21".to_owned()],
            vec!["2026-11-22".to_owned()],
        ]
    );
    assert_eq!(
        report.metadata["days_closed"],
        "2026-11-20,2026-11-21,2026-11-22"
    );
    assert_eq!(day_rows(&w).len(), 3);
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 3);
}

#[test]
fn a_backlog_that_fails_before_its_commit_closes_no_day_and_the_next_run_closes_all() {
    // R2 of the backlog close: the days are closed in one transaction, so a
    // failure after every day's statement leaves no day's rows and no day
    // recorded, and the next run closes all three.
    let w = World::new("daily-backlog-rolls-back");
    {
        let lake = w.open();
        flat(&lake, 0..72, true);
    }
    let at = "2026-11-23T00:50:00Z";
    super::close::statements::take();
    let report = run_hooked(
        &w.config,
        &FakeClock::at(at),
        nowhere(),
        &w.backend(),
        None,
        &|| Err(io_failure(&io::Error::other("x"), "hook")),
        &export::publish,
    );
    assert_ne!(code(&report), 0, "{report:?}");
    // It failed after every day's statement had run.
    assert_eq!(
        super::close::statements::take(),
        vec![
            vec!["2026-11-20".to_owned()],
            vec!["2026-11-21".to_owned()],
            vec!["2026-11-22".to_owned()],
        ]
    );
    assert!(format!("{report:?}").contains("hook"), "{report:?}");
    assert!(day_rows(&w).is_empty(), "{:?}", day_rows(&w));
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 0);

    let report = go_at(&w, at, None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(
        report.metadata["days_closed"],
        "2026-11-20,2026-11-21,2026-11-22"
    );
    assert_eq!(day_rows(&w).len(), 3);
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 3);
}

#[test]
fn daily_closes_a_day_whose_midnight_is_past_the_keep_but_whose_hours_remain() {
    // At 2026-12-30 00:50 the oldest hour kept is 2026-12-02 00:50. The day
    // 2026-12-02 has its 00:00 past the keep and its other hours in the lake:
    // it is closed (expiry runs after the close). 2026-12-01 has none left: it
    // is closable, is not closed, and is named in a warning, as is every older
    // day. 2026-12-29 is closed as ever.
    let w = World::new("daily-too-old");
    {
        let lake = w.open();
        flat(&lake, 0..24, true);
        let market = quoted(MARKET.as_str());
        let gaps: Vec<String> = (24..24 * 39)
            .filter(|n| !(24 * 11..24 * 13).contains(n))
            .map(|n| format!("({market}, {0}, {0})", at(n)))
            .collect();
        lake.execute(
            &format!("INSERT INTO meta.gap VALUES {};", gaps.join(", ")),
            "seeding gaps",
        )
        .unwrap();
        flat(&lake, 24 * 11..24 * 13, false);
        flat(&lake, 24 * 39..24 * 40, false);
    }
    let report = go_at(&w, "2026-12-30T00:50:00Z", None);
    assert_eq!(code(&report), 0, "{report:?}");
    let rows = day_rows(&w);
    assert!(only_day(rows.clone(), "2026-11-20").is_empty());
    assert!(only_day(rows.clone(), "2026-12-01").is_empty());
    assert_eq!(only_day(rows.clone(), "2026-12-02").len(), 1);
    assert_eq!(only_day(rows, "2026-12-29").len(), 1);
    // 1.10: a day that could not be closed is a warning.
    assert_eq!(report.outcome, Severity::Warning, "{report:?}");
    assert_eq!(report.reason, "DAY_EXPIRED_UNCLOSED");
    let expired = &report.metadata["days_expired_unclosed"];
    assert!(expired.starts_with("2026-11-20,2026-11-21,"), "{expired}");
    assert!(expired.ends_with(",2026-12-01"), "{expired}");
    assert!(!expired.contains("2026-12-02"), "{expired}");
}

#[test]
fn daily_warns_once_of_a_day_that_expired_unclosed() {
    // Same lake as above, a night later: the days named are recorded and are
    // not named again.
    let w = world("daily-too-old-once");
    {
        let lake = w.open();
        let market = quoted(MARKET.as_str());
        let gaps: Vec<String> = (24..24 * 40)
            .map(|n| format!("({market}, {0}, {0})", at(n)))
            .collect();
        lake.execute(
            &format!("INSERT INTO meta.gap VALUES {};", gaps.join(", ")),
            "seeding gaps",
        )
        .unwrap();
        flat(&lake, 24 * 40..24 * 41, false);
    }
    let first = go_at(&w, "2026-12-30T00:50:00Z", None);
    assert_eq!(code(&first), 0, "{first:?}");
    assert!(first.metadata["days_expired_unclosed"].ends_with(",2026-12-01"));
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_expired"), 12);
    let next = go_at(&w, "2026-12-31T00:50:00Z", None);
    assert_eq!(code(&next), 0, "{next:?}");
    assert!(
        !next.metadata.contains_key("days_expired_unclosed"),
        "{next:?}"
    );
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_expired"), 12);
}

#[test]
fn daily_closes_a_day_with_no_item_row_once() {
    // The lake holds hours with no listing: the day closes to no `item_day`
    // rows, is recorded closed, and a later run does not close it again.
    let w = World::new("daily-empty-day");
    {
        let lake = w.open();
        let market = quoted(MARKET.as_str());
        let rows: Vec<String> = (0..24)
            .map(|n| format!("({market}, {0}, 'bronze/x.parquet', NULL, {0})", at(n)))
            .collect();
        lake.execute(
            &format!("INSERT INTO meta.processed VALUES {};", rows.join(", ")),
            "seeding processed hours",
        )
        .unwrap();
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.metadata["days_closed"], "2026-11-20");
    assert!(day_rows(&w).is_empty());
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 1);
    let again = go_at(&w, "2026-11-21T00:55:00Z", None);
    assert_eq!(again.metadata["days_closed"], "", "{again:?}");
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 1);
}

#[test]
fn daily_records_a_day_held_in_item_day_and_never_recomputes_it() {
    // A lake rebuilt from bronze with `item_day` restored has no
    // `meta.day_closed`: the day is closed already, its rows are never
    // recomputed, and the close only records it.
    let w = world("daily-close-restored");
    let first = go(&w);
    assert_eq!(code(&first), 0, "{first:?}");
    let closed = day_rows(&w);
    assert_eq!(closed.len(), 1);
    // A value the close would not compute, to show the rows are not recomputed.
    w.open()
        .execute(
            "UPDATE gold.item_day SET hours_held = 1; DELETE FROM meta.day_closed;",
            "restoring the day",
        )
        .unwrap();
    let kept = day_rows(&w);
    assert_ne!(kept, closed);
    let again = go(&w);
    assert_eq!(code(&again), 0, "{again:?}");
    assert_eq!(again.metadata["days_closed"], "", "{again:?}");
    assert_eq!(day_rows(&w), kept);
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 1);
}

#[test]
fn daily_records_every_closed_day_in_meta_day_closed() {
    // DC: two days closed in one run are both recorded in `meta.day_closed`,
    // and nothing else is.
    let w = World::new("daily-records-days");
    {
        let lake = w.open();
        flat(&lake, 0..48, true);
    }
    let report = go_at(&w, "2026-11-22T00:50:00Z", None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.metadata["days_closed"], "2026-11-20,2026-11-21");
    let recorded: String = w
        .open()
        .connection()
        .query_row(
            "SELECT string_agg(CAST(day AS VARCHAR), ',' ORDER BY day) FROM meta.day_closed",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded, "2026-11-20,2026-11-21");
}

#[test]
fn rebuild_with_item_day_restored_records_those_days_and_does_not_recompute() {
    // DC, L4: a lake rebuilt from bronze with `item_day` restored for two days
    // has no `meta.day_closed`: the run records both and leaves their rows.
    let w = World::new("daily-rebuild-restored");
    {
        let lake = w.open();
        flat(&lake, 0..48, true);
    }
    let first = go_at(&w, "2026-11-22T00:50:00Z", None);
    assert_eq!(code(&first), 0, "{first:?}");
    w.open()
        .execute(
            "UPDATE gold.item_day SET hours_held = 1; DELETE FROM meta.day_closed;",
            "restoring the days",
        )
        .unwrap();
    let restored = day_rows(&w);
    assert_eq!(restored.len(), 2);
    let again = go_at(&w, "2026-11-22T00:55:00Z", None);
    assert_eq!(code(&again), 0, "{again:?}");
    assert_eq!(again.metadata["days_closed"], "", "{again:?}");
    assert_eq!(day_rows(&w), restored, "not recomputed");
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 2);
}

#[test]
fn daily_report_is_a_warning_when_any_warning_was_raised() {
    // 1.10: a warning from any step makes the report a warning, with exit 0;
    // a run that raised none is Ok. Here a close over its bound, then a push
    // that needed a retry.
    let w = world("daily-warn-clean");
    let report = go(&w);
    assert_eq!((code(&report), report.outcome), (0, Severity::Ok));

    let w = world("daily-warn-close");
    let clock = FakeClock::at(NOW);
    let report = run_hooked(
        &w.config,
        &clock,
        nowhere(),
        &w.backend(),
        None,
        &|| {
            clock.sleep(DAY_CLOSE_BOUND + secs(1));
            Ok(())
        },
        &export::publish,
    );
    assert_eq!((code(&report), report.outcome), (0, Severity::Warning));

    let mut w = world("daily-warn-push");
    with_bucket(&mut w);
    let bucket = Bucket::default();
    bucket.busy("daily/item.parquet", 1, None);
    let report = go_clock(&w, &FakeClock::at(NOW), Some(&bucket));
    assert_eq!((code(&report), report.outcome), (0, Severity::Warning));
}

#[test]
fn daily_push_after_retries_is_a_warning_with_exit_0() {
    // 1.10: a push that needed a retry and then succeeded is a warning naming
    // the object, and the exit is 0.
    let mut w = world("daily-push-warns");
    with_bucket(&mut w);
    let bucket = Bucket::default();
    bucket.busy("daily/item.parquet", 1, None);
    let report = go_clock(&w, &FakeClock::at(NOW), Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.outcome, Severity::Warning);
    assert_eq!(report.reason, "PUSHED_AFTER_RETRIES");
    assert_eq!(
        report.metadata["objects_pushed_after_retries"],
        "daily/item.parquet"
    );
}

#[test]
fn daily_push_records_a_path_only_after_its_push_succeeded() {
    // K5: the record holds the bucket's name, then each host path once its
    // push succeeded: the one the bucket refused is not in it.
    let mut w = world("daily-push-path-after-success");
    with_bucket(&mut w);
    host_file(&w, KEPT_SNAPSHOT, b"snapshot");
    host_file(&w, "bronze/commodities/eu/2026-11-20T11.parquet", b"next");
    let bucket = Bucket::default();
    bucket.refusing("T10.parquet", ErrorType::Unexpected);
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    let held = push::pushed(&w.config.data_dir, "bucket").unwrap();
    assert!(held.contains("bronze/commodities/eu/2026-11-20T11.parquet"));
    assert!(!held.contains(KEPT_SNAPSHOT), "{held:?}");
}

#[test]
fn a_failed_close_records_no_day_closed() {
    let w = world("daily-close-rolls-back");
    let report = hooked(&w, &|| Err(io_failure(&io::Error::other("x"), "hook")));
    assert_ne!(code(&report), 0);
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 0);
}

#[test]
fn daily_closes_the_day_from_what_the_transform_wrote() {
    // The whole path: bronze snapshots to gold by `dp transform`, then `dp
    // daily`. A second listing at 95 for one hour is the day's lowest and
    // posts a unit; default N at 00:00 is 1, so the fill price is the lowest.
    let w = World::new("daily-from-transform");
    for n in 0..24 {
        let mut listings = vec![l(1, 100, 5)];
        if n == 5 {
            listings.push(l(2, 95, 1));
        }
        w.snapshot(n, &listings);
    }
    let report = w.run();
    assert_eq!(code(&report), 0, "{report:?}");
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    let rows = day_rows(&w);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, Some(95));
    assert_eq!(rows[0].3.as_deref(), Some("100.00"));
    assert_eq!(rows[0].4, 1);
    assert_eq!(rows[0].5, Some(1));
    assert_eq!(rows[0].8, 24);
}

// ----------------------------------------------------------- before the pivot

#[test]
fn daily_exits_2_on_a_full_disk_without_closing_the_day() {
    // D29.3, DX, O17: the commit is not reached, so the day is not closed and
    // nothing after the pivot is done.
    let w = world("daily-disk-full");
    host_file(&w, OLD_SNAPSHOT, b"old");
    let report = hooked(&w, &|| {
        Err(io_failure(
            &io::Error::from(io::ErrorKind::StorageFull),
            "writing",
        ))
    });
    assert_eq!(code(&report), 2, "{report:?}");
    assert_eq!(report.reason, "DISK_FULL");
    assert!(day_rows(&w).is_empty());
    assert!(w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert!(!export::export_dir(&w.config.data_dir).exists());
    // The next run, with room, closes it.
    assert_eq!(code(&go(&w)), 0);
    assert_eq!(day_rows(&w).len(), 1);
}

#[test]
fn daily_exits_70_on_an_unexpected_error_before_the_pivot() {
    // D29.4, DX, O18.
    let w = world("daily-unexpected");
    let report = hooked(&w, &|| Err(Failure::unexpected("BOOM", "Unexpected.")));
    assert_eq!(code(&report), 70, "{report:?}");
    assert!(day_rows(&w).is_empty());
}

#[test]
fn daily_exits_75_when_the_lock_wait_runs_out() {
    // D29.1, D16.3, O37: the lock is held past the lock wait, 10 minutes by
    // the clock, and nothing is changed.
    let w = world("daily-lock");
    let clock = FakeClock::at(NOW);
    let _held = lock::acquire(&w.config.lock_file, Duration::ZERO, &clock).unwrap();
    let report = run_with(&w.config, &clock, nowhere(), &w.backend(), None);
    assert_eq!(code(&report), 75, "{report:?}");
    assert_eq!(report.reason, "LOCK_WAIT_EXPIRED");
    let waited: Duration = clock.slept().iter().sum();
    assert_eq!(waited, LOCK_WAIT);
    assert!(day_rows(&w).is_empty());
}

/// A clock that lets go of the lock it was given the first time it waits.
struct ReleasesOnWait {
    inner: FakeClock,
    held: RefCell<Option<lock::Lock>>,
}

impl Clock for ReleasesOnWait {
    fn now(&self) -> DateTime<Utc> {
        self.inner.now()
    }

    fn sleep(&self, duration: Duration) {
        self.held.borrow_mut().take();
        self.inner.sleep(duration);
    }
}

#[test]
fn a_lock_released_inside_the_wait_is_taken() {
    // D16.2: held when `dp daily` starts, released a second later: it waits that
    // long and then runs.
    let w = world("daily-lock-released");
    let inner = FakeClock::at(NOW);
    let held = lock::acquire(&w.config.lock_file, Duration::ZERO, &inner).unwrap();
    let clock = ReleasesOnWait {
        inner,
        held: RefCell::new(Some(held)),
    };
    let report = run_with(&w.config, &clock, nowhere(), &w.backend(), None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(clock.inner.slept().len(), 1);
    assert_eq!(day_rows(&w).len(), 1);
}

// ------------------------------------------------------------ the export

#[test]
fn daily_re_exports_item_day_after_closing_so_the_export_holds_the_closed_day() {
    // E1, O36: the export's `item_day.parquet` holds the day just closed.
    let w = world("daily-export");
    assert_eq!(code(&go(&w)), 0);
    let file = export::export_dir(&w.config.data_dir).join("item_day.parquet");
    let rows: i64 = Connection::open_in_memory()
        .unwrap()
        .query_row(
            &format!(
                "SELECT count(*) FROM read_parquet({})",
                quoted(&file.to_string_lossy())
            ),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
}

// ------------------------------------------------------------ the bucket

#[test]
fn daily_pushes_item_day_item_and_refresh_move_to_the_bucket() {
    // D25.4, O57, K2, BK: copies of the export's, equal to it; and each bronze
    // file at its host path.
    let mut w = world("daily-push");
    with_bucket(&mut w);
    host_file(&w, KEPT_SNAPSHOT, b"snapshot");
    item_file(
        &w,
        "2026-11-20T103600",
        &[(9, "2026-11-20 10:36:00+00", 200, Some("{}"))],
    );
    host_file(
        &w,
        "bronze/items/2026-11-20T113600.parquet.9-aa.tmp",
        b"half",
    );
    let bucket = Bucket::default();
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(
        bucket.objects(),
        [
            "daily/item_day.parquet",
            "daily/item.parquet",
            "daily/refresh_move.parquet",
            "bronze/commodities/eu/2026-11-20T10.parquet",
            "bronze/items/2026-11-20T103600.parquet",
        ]
    );
    let export = export::export_dir(&w.config.data_dir);
    let held = bucket.held.borrow();
    assert_eq!(
        held[0].1,
        fs::read(export.join("item_day.parquet")).unwrap()
    );
    assert_eq!(held[1].1, fs::read(export.join("item.parquet")).unwrap());
    assert_eq!(
        held[2].1,
        fs::read(export.join("refresh_move.parquet")).unwrap()
    );
    assert_eq!(held[3].1, b"snapshot");
    assert_eq!(report.metadata["objects_pushed"], "5");
}

#[test]
fn daily_pushes_each_bronze_file_once_and_the_daily_files_every_run() {
    // D25.1, D25.2: a file the bucket holds is not pushed again; the daily
    // copies are rewritten, so they are.
    let mut w = world("daily-push-once");
    with_bucket(&mut w);
    host_file(&w, KEPT_SNAPSHOT, b"snapshot");
    let bucket = Bucket::default();
    assert_eq!(code(&go_at(&w, NOW, Some(&bucket))), 0);
    bucket.forget();
    host_file(&w, "bronze/commodities/eu/2026-11-20T11.parquet", b"next");
    assert_eq!(code(&go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket))), 0);
    assert_eq!(
        bucket.objects(),
        [
            "daily/item_day.parquet",
            "daily/item.parquet",
            "daily/refresh_move.parquet",
            "bronze/commodities/eu/2026-11-20T11.parquet",
        ]
    );
}

#[test]
fn a_refused_refresh_move_is_that_objects_error_and_the_rest_are_pushed() {
    // As item_day's and item's: its object is refused, the others are pushed,
    // the day stays closed, and the next run pushes it again.
    let mut w = world("daily-push-refresh-move-fails");
    with_bucket(&mut w);
    host_file(&w, KEPT_SNAPSHOT, b"snapshot");
    let bucket = Bucket::default();
    bucket.refusing("daily/refresh_move.parquet", ErrorType::Unexpected);
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(
        report.errors[0].metadata["object"],
        "daily/refresh_move.parquet"
    );
    assert_eq!(day_rows(&w).len(), 1);
    assert_eq!(
        bucket.objects(),
        [
            "daily/item_day.parquet",
            "daily/item.parquet",
            KEPT_SNAPSHOT
        ]
    );

    bucket.accepting();
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(
        bucket
            .objects()
            .contains(&"daily/refresh_move.parquet".to_owned())
    );
}

#[test]
fn daily_push_500_is_that_objects_error_and_the_rest_are_pushed() {
    // D29.5, DX, O54, S59: the day stays closed, the other files are pushed, the
    // one refused is not recorded, and the next run pushes it.
    let mut w = world("daily-push-fails");
    with_bucket(&mut w);
    host_file(&w, KEPT_SNAPSHOT, b"snapshot");
    host_file(&w, "bronze/commodities/eu/2026-11-20T11.parquet", b"next");
    let bucket = Bucket::default();
    bucket.refusing("T10.parquet", ErrorType::Unexpected);
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].metadata["object"], KEPT_SNAPSHOT);
    assert_eq!(day_rows(&w).len(), 1);
    assert!(
        bucket
            .objects()
            .contains(&"bronze/commodities/eu/2026-11-20T11.parquet".to_owned())
    );
    let closed = day_rows(&w);

    bucket.accepting();
    bucket.forget();
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(
        bucket
            .objects()
            .contains(&"bronze/commodities/eu/2026-11-20T10.parquet".to_owned())
    );
    assert!(
        !bucket
            .objects()
            .contains(&"bronze/commodities/eu/2026-11-20T11.parquet".to_owned())
    );
    assert_eq!(day_rows(&w), closed);
}

#[test]
fn a_push_ends_where_the_bucket_cannot_be_reached_and_says_how_many_were_left() {
    // D29.5: what every later push would meet is met once.
    let mut w = world("daily-push-down");
    with_bucket(&mut w);
    for n in 10..14 {
        host_file(
            &w,
            &format!("bronze/commodities/eu/2026-11-20T{n}.parquet"),
            b"x",
        );
    }
    let bucket = Bucket::default();
    bucket.refusing("daily/item.parquet", ErrorType::TechnicalBlip);
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(report.errors.len(), 1);
    // The daily files come first: item_day is put, item is refused, and
    // refresh_move and the four bronze files after it are left.
    assert_eq!(report.errors[0].metadata["left"], "5");
    assert_eq!(bucket.objects(), ["daily/item_day.parquet"]);
}

fn bronze_hours(w: &World, hours: std::ops::Range<u32>) {
    for n in hours {
        host_file(
            w,
            &format!("bronze/commodities/eu/2026-11-20T{n}.parquet"),
            b"x",
        );
    }
}

fn reasons(report: &Report) -> Vec<&str> {
    report.errors.iter().map(|e| e.reason.as_str()).collect()
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn daily_push_retries_a_blip_with_backoff_up_to_three_attempts() {
    // 5.1.1 *Restarts and recovery*, 1.10 limits: the backoff doubles from
    // its first wait, and a success resets it.
    let mut w = world("daily-push-busy");
    with_bucket(&mut w);
    let bucket = Bucket::default();
    bucket.busy("daily/item.parquet", 2, None);
    let clock = FakeClock::at(NOW);
    let report = go_clock(&w, &clock, Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    // 1.10: a retry that cleared the blip is a warning, as collect's is.
    assert_eq!(report.outcome, Severity::Warning);
    assert_eq!(report.reason, "PUSHED_AFTER_RETRIES");
    assert_eq!(
        report.metadata["objects_pushed_after_retries"],
        "daily/item.parquet"
    );
    assert_eq!(
        bucket.objects(),
        [
            "daily/item_day.parquet",
            "daily/item.parquet",
            "daily/refresh_move.parquet"
        ]
    );
    assert_eq!(clock.slept(), [secs(30), secs(60)]);
    assert_eq!(
        bucket
            .attempts
            .borrow()
            .iter()
            .filter(|o| o.ends_with("item.parquet"))
            .count(),
        3
    );
}

#[test]
fn daily_push_honours_the_buckets_retry_after() {
    let mut w = world("daily-push-retry-after");
    with_bucket(&mut w);
    let bucket = Bucket::default();
    bucket.busy("daily/item_day.parquet", 1, Some(secs(7)));
    let clock = FakeClock::at(NOW);
    let report = go_clock(&w, &clock, Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(clock.slept(), [secs(7)]);
}

#[test]
fn a_push_that_needed_no_retry_is_no_warning() {
    let mut w = world("daily-push-no-retry");
    with_bucket(&mut w);
    let report = go_at(&w, NOW, Some(&Bucket::default()));
    assert_eq!(report.outcome, Severity::Ok, "{report:?}");
    assert!(!report.metadata.contains_key("objects_pushed_after_retries"));
}

#[test]
fn a_bucket_still_busy_after_its_attempts_ends_the_push_and_says_how_many_were_left() {
    // BUCKET_PUSH_ATTEMPTS attempts, then what every later object would meet.
    let mut w = world("daily-push-busy-always");
    with_bucket(&mut w);
    bronze_hours(&w, 10..12);
    let bucket = Bucket::default();
    bucket.busy("daily/item.parquet", 99, None);
    let report = go_clock(&w, &FakeClock::at(NOW), Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].metadata["attempts"], "3");
    assert_eq!(report.errors[0].metadata["left"], "3");
    assert_eq!(bucket.objects(), ["daily/item_day.parquet"]);
    assert_eq!(bucket.attempts.borrow().len(), 4);
}

#[test]
fn daily_push_starts_no_attempt_or_wait_that_could_end_after_the_deadline() {
    // Started at 00:50 and closed by 01:20, the deadline is 01:25: a wait of 2
    // minutes and then an attempt of up to 5 would end after it.
    let mut w = world("daily-push-busy-deadline");
    with_bucket(&mut w);
    let bucket = Bucket::default();
    bucket.busy("daily/item.parquet", 99, Some(secs(120)));
    let clock = FakeClock::at(NOW);
    let report = go_slow(&w, &clock, nowhere(), Some(&bucket), secs(30 * 60));
    assert_eq!(code(&report), 3, "{report:?}");
    // Only the close's time passed: the push waited for nothing.
    assert_eq!(clock.slept(), [secs(30 * 60)]);
    assert_eq!(report.errors[0].metadata["attempts"], "1");
}

#[test]
fn no_object_is_started_that_cannot_end_before_the_deadline() {
    // Started at 00:50 the deadline is 01:25 and an attempt may take 5 minutes:
    // with each taking 15, the third starts at 01:20 and the fourth does not.
    let mut w = world("daily-push-deadline");
    with_bucket(&mut w);
    bronze_hours(&w, 10..14);
    let bucket = Bucket::default();
    let clock = std::rc::Rc::new(FakeClock::at(NOW));
    bucket.taking(&clock, Duration::from_secs(15 * 60));
    let report = go_clock(&w, &clock, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(
        bucket.objects(),
        [
            "daily/item_day.parquet",
            "daily/item.parquet",
            "daily/refresh_move.parquet"
        ]
    );
    let left: Vec<_> = report
        .errors
        .iter()
        .filter(|e| e.reason == "DAILY_LEFT_FOR_NEXT_RUN")
        .collect();
    assert_eq!(left[0].metadata["doing"], "pushing to the bucket");
    assert_eq!(left[0].metadata["left"], "4");
    // The lake's deletions, started after it, are left too.
    assert!(
        left.iter()
            .any(|e| e.metadata["doing"] == "deleting the lake's rows and files")
    );

    // The next run pushes the rest, and the day stays closed.
    *bucket.takes.borrow_mut() = None;
    bucket.forget();
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(bucket.objects().len(), 3 + 4);
    assert_eq!(day_rows(&w).len(), 1);
}

#[test]
fn daily_push_skips_a_bronze_file_it_cannot_read() {
    // 1.10: a local failure is the file's. The run still exits 3 and the next
    // one asks for the file again.
    let mut w = world("daily-push-local");
    with_bucket(&mut w);
    bronze_hours(&w, 10..14);
    let bucket = Bucket::default();
    bucket.refusing_with("T11.parquet", || {
        io_failure(
            &io::Error::from(io::ErrorKind::PermissionDenied),
            "opening a file",
        )
    });
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(reasons(&report), ["LOCAL_IO_FAILED"]);
    assert!(!report.errors[0].metadata.contains_key("left"));
    let pushed = bucket.objects();
    for n in [10, 12, 13] {
        assert!(pushed.contains(&format!("bronze/commodities/eu/2026-11-20T{n}.parquet")));
    }
    assert!(!pushed.iter().any(|o| o.contains("T11")));

    bucket.accepting();
    bucket.forget();
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(bucket.objects().iter().any(|o| o.contains("T11")));
}

#[test]
fn daily_push_ends_where_access_is_refused_and_says_how_many_were_left() {
    let mut w = world("daily-push-access");
    with_bucket(&mut w);
    bronze_hours(&w, 10..14);
    let bucket = Bucket::default();
    bucket.refusing_with("T11.parquet", || {
        Failure::stop(
            ErrorType::TechnicalFundamental,
            transport::ACCESS_REFUSED,
            "Refused.",
        )
    });
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].metadata["left"], "2");
}

#[test]
fn daily_push_of_another_buckets_record_is_read_as_empty() {
    // The record names its bucket: one of another is read as empty, so a host
    // snapshot is pushed to this bucket and not deleted until it is there.
    let record = |header: &str| format!("{header}\n{OLD_SNAPSHOT}\n");
    let mut w = world("daily-push-record");
    with_bucket(&mut w);
    host_file(&w, OLD_SNAPSHOT, b"old");
    host_file(
        &w,
        "state/bucket-pushed.txt",
        record("bucket: other").as_bytes(),
    );
    let bucket = Bucket::default();
    bucket.refusing("2026-11-13T23", ErrorType::Unexpected);
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert!(w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert_eq!(report.metadata["snapshots_waiting_for_the_bucket"], "1");

    // Its own record is trusted: the snapshot is not pushed again and goes.
    let w = {
        let mut w = world("daily-push-record-own");
        with_bucket(&mut w);
        host_file(&w, OLD_SNAPSHOT, b"old");
        host_file(
            &w,
            "state/bucket-pushed.txt",
            record("bucket: bucket").as_bytes(),
        );
        w
    };
    let bucket = Bucket::default();
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!bucket.objects().contains(&OLD_SNAPSHOT.to_owned()));
    assert!(!w.config.data_dir.join(OLD_SNAPSHOT).exists());
}

#[test]
fn daily_starts_no_gated_step_after_its_deadline() {
    // Started at 00:52 the close takes until 01:26, past the deadline (the lock
    // wait before the 01:35 hourly run): the day is closed and exported, and
    // the lake's deletions and the items asked again are left for the next run.
    let mut w = world_with_secret("daily-deadline");
    with_bucket(&mut w);
    items_that_answered_404(&w);
    let past = FOUR_WEEKS_BEFORE_MIDNIGHT;
    old_gold(&w, past - 1);
    let stub = blizzard(&[
        (7, ResponseTemplate::new(404)),
        (8, ResponseTemplate::new(404)),
    ]);
    let bucket = Bucket::default();
    let report = go_slow(
        &w,
        &FakeClock::at("2026-11-21T00:52:00Z"),
        stub.endpoints(),
        Some(&bucket),
        secs(34 * 60),
    );
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(day_rows(&w).len(), 1);
    assert!(bucket.objects().is_empty());
    assert_eq!(
        reasons(&report),
        [
            "DAILY_LEFT_FOR_NEXT_RUN",
            "DAILY_LEFT_FOR_NEXT_RUN",
            "DAILY_LEFT_FOR_NEXT_RUN"
        ]
    );
    assert!(item_requests(&stub).is_empty());
    assert_eq!(
        count(
            &w,
            &format!(
                "SELECT count(*) FROM gold.item_hour WHERE hour_number(hour) < {}",
                h(0).0
            )
        ),
        1
    );
}

#[test]
fn daily_warnings_are_logged_when_raised() {
    // A run killed after the pivot has logged what the close raised.
    let w = world("daily-close-warnings-logged");
    let clock = FakeClock::at(NOW);
    let (report, text) = logging(|| {
        run_hooked(
            &w.config,
            &clock,
            nowhere(),
            &w.backend(),
            None,
            &|| {
                clock.sleep(DAY_CLOSE_BOUND + secs(1));
                Ok(())
            },
            &|lake, file, select| {
                tracing::warn!("AFTER_THE_PIVOT");
                export::publish(lake, file, select)
            },
        )
    });
    assert_eq!(report.reason, "DAY_CLOSE_OVER_BOUND", "{report:?}");
    let warned = text.find("DAY_CLOSE_OVER_BOUND").expect(&text);
    let after = text.find("AFTER_THE_PIVOT").expect(&text);
    assert!(warned < after, "{text}");
}

#[test]
fn daily_close_over_15_minutes_is_a_warning_and_completes() {
    // The hook runs inside the close: it makes the close take longer.
    for (took, over) in [
        (DAY_CLOSE_BOUND, "false"),
        (DAY_CLOSE_BOUND + secs(1), "true"),
    ] {
        let w = world("daily-close-bound");
        let clock = FakeClock::at(NOW);
        let report = run_hooked(
            &w.config,
            &clock,
            nowhere(),
            &w.backend(),
            None,
            &|| {
                clock.sleep(took);
                Ok(())
            },
            &export::publish,
        );
        assert_eq!(code(&report), 0, "{report:?}");
        assert_eq!(report.metadata["close_over_bound"], over);
        // 1.10: a close over the bound is a warning, and only then.
        let expected = if over == "true" {
            Severity::Warning
        } else {
            Severity::Ok
        };
        assert_eq!(report.outcome, expected, "{report:?}");
        if over == "true" {
            assert_eq!(report.reason, "DAY_CLOSE_OVER_BOUND");
        }
        assert_eq!(day_rows(&w).len(), 1);
        drop(w);
    }
}

// ------------------------------------------------------------------ expiry

#[test]
fn daily_deletes_host_snapshot_files_older_than_7_days_once_the_bucket_holds_them() {
    // K2, D25.1, D24, O35: past the keep and held by the bucket goes; within the
    // keep stays.
    let mut w = world("daily-expire-held");
    with_bucket(&mut w);
    host_file(&w, OLD_SNAPSHOT, b"old");
    host_file(&w, KEPT_SNAPSHOT, b"new");
    let bucket = Bucket::default();
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(bucket.objects().contains(&OLD_SNAPSHOT.to_owned()));
    assert!(!w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert!(w.config.data_dir.join(KEPT_SNAPSHOT).exists());
}

#[test]
fn daily_keeps_host_bronze_the_bucket_lacks() {
    // K2, D25.2: the push failed, so the file the bucket lacks stays, however
    // old; the next run pushes it and then deletes it.
    let mut w = world("daily-expire-lacking");
    with_bucket(&mut w);
    host_file(&w, OLD_SNAPSHOT, b"old");
    let bucket = Bucket::default();
    bucket.refusing("2026-11-13T23", ErrorType::Unexpected);
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert!(w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert_eq!(report.metadata["snapshots_waiting_for_the_bucket"], "1");

    bucket.accepting();
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(bucket.objects().contains(&OLD_SNAPSHOT.to_owned()));
    assert!(!w.config.data_dir.join(OLD_SNAPSHOT).exists());
}

#[test]
fn daily_deletes_host_bronze_older_than_7_days_without_a_bucket() {
    // K2, D25.3: no bucket, so past the keep is enough.
    let w = world("daily-expire-no-bucket");
    host_file(&w, OLD_SNAPSHOT, b"old");
    host_file(&w, KEPT_SNAPSHOT, b"new");
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert!(w.config.data_dir.join(KEPT_SNAPSHOT).exists());
}

#[test]
fn daily_keeps_host_item_files() {
    // K2, D25.5, O57: an item file is kept however old, pushed or not.
    let mut w = world("daily-keep-items");
    let old_items = "bronze/items/2026-01-01T010101.parquet";
    // Bronze's snapshot folder exists, so the deletion of snapshots runs.
    host_file(&w, OLD_SNAPSHOT, b"old");
    item_file(
        &w,
        "2026-01-01T010101",
        &[(9, "2026-01-01 01:01:01+00", 200, Some("{}"))],
    );
    assert_eq!(code(&go(&w)), 0);
    assert!(w.config.data_dir.join(old_items).exists());
    with_bucket(&mut w);
    let bucket = Bucket::default();
    assert_eq!(code(&go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket))), 0);
    assert!(bucket.objects().contains(&old_items.to_owned()));
    assert!(w.config.data_dir.join(old_items).exists());
}

#[test]
fn the_keep_of_a_snapshot_is_by_its_hour_and_exactly_the_keep_stays() {
    // D24.2, D24.3, D24.4: an hour is past the 7 days when its start plus the
    // keep is before now.
    let w = world("daily-expire-boundary");
    let exact = "bronze/commodities/eu/2026-11-14T01.parquet";
    let before = "bronze/commodities/eu/2026-11-14T00.parquet";
    host_file(&w, exact, b"x");
    host_file(&w, before, b"x");
    let report = go_at(&w, "2026-11-21T01:00:00Z", None);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(w.config.data_dir.join(exact).exists());
    assert!(!w.config.data_dir.join(before).exists());
}

/// Seeds two hours of gold for item 1 outside the day, which no hour of `meta`
/// says is processed.
fn old_gold(w: &World, n: i64) {
    w.open()
        .execute(
            &format!(
                "INSERT INTO gold.item_hour VALUES (1, {0}, 5, 1, 1, 0, 0, 0, 0, 0, 1); \
                 INSERT INTO gold.price_level_hour VALUES (1, {0}, 5, 1, 1);",
                at(n)
            ),
            "seeding old gold",
        )
        .unwrap();
}

/// The hour 4 weeks before 2026-11-21 00:00, as the hour number the test day
/// counts from.
const FOUR_WEEKS_BEFORE_MIDNIGHT: i64 = 24 - 28 * 24;

#[test]
fn daily_deletes_hourly_gold_older_than_4_weeks() {
    // K1, D24.1 to D24.4, O34, S42: at 00:50 the hour 4 weeks before that day's
    // 00:00 is past the keep and the hour after it is not; both gold tables.
    let w = world("daily-expire-gold");
    let past = FOUR_WEEKS_BEFORE_MIDNIGHT;
    old_gold(&w, past - 1);
    old_gold(&w, past);
    old_gold(&w, past + 1);
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    let hours = |table: &str| {
        let lake = w.open();
        let mut statement = lake
            .connection()
            .prepare(&format!(
                "SELECT hour_number(hour) FROM gold.{table} WHERE hour_number(hour) < {} ORDER BY 1",
                h(0).0
            ))
            .unwrap();
        statement
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let kept = [h(past + 1).0];
    assert_eq!(hours("item_hour"), kept);
    assert_eq!(hours("price_level_hour"), kept);
    assert_eq!(report.metadata["rows_deleted"], "4");
}

// ------------------------------------------------------ the snapshot expiry

/// Runs the deletions at `NOW` as under DuckLake, on a plain lake where table
/// macros stand in for DuckLake's three functions: `ducklake_snapshots` lists
/// `snapshots`, and the expiry and the clean-up select `expire` and `cleanup`.
fn expiry_over_stand_ins(
    name: &str,
    snapshots: &str,
    expire: &str,
    cleanup: &str,
) -> (Report, Vec<Report>) {
    let w = World::new(name);
    let lake = w.open();
    lake.execute(
        &format!(
            "CREATE MACRO ducklake_snapshots(c) AS TABLE \
             SELECT * FROM (VALUES {snapshots}) AS v(snapshot_id, snapshot_time); \
             CREATE MACRO ducklake_expire_snapshots(c, versions := NULL) AS TABLE \
             SELECT {expire}; \
             CREATE MACRO ducklake_cleanup_old_files(c, cleanup_all := false) AS TABLE \
             SELECT {cleanup};"
        ),
        "standing in for DuckLake",
    )
    .unwrap();
    let clock = FakeClock::at(NOW);
    let held = crate::guard::take(&w.config, &clock).unwrap();
    let backend = Backend::DuckLake {
        data_dir: w.config.data_dir.clone(),
    };
    let steps = Steps {
        config: &w.config,
        clock: &clock,
        endpoints: nowhere(),
        backend: &backend,
        transport: None,
        before_commit: &|| Ok(()),
        write: &export::publish,
        held: &held,
    };
    let (mut report, mut errors) = (Report::ok(), Vec::new());
    let now = clock.now();
    steps.expire(&lake, now, deadline(now), &mut errors, &mut report);
    (report, errors)
}

/// Two snapshots older than the keep at `NOW`, and the latest.
const OLD_SNAPSHOTS: &str = "(1, CAST('2026-11-13 00:00:00+00' AS TIMESTAMPTZ)), \
     (2, CAST('2026-11-14 00:35:00+00' AS TIMESTAMPTZ)), \
     (3, CAST('2026-11-14 00:50:00+00' AS TIMESTAMPTZ))";

fn assert_carried(errors: &[Report], detail: &str) {
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].outcome, Severity::Error);
    assert_eq!(errors[0].reason, "LAKE_FAILED");
    assert_eq!(errors[0].metadata["doing"], "cleaning up the lake's files");
    assert!(errors[0].metadata["detail"].contains(detail), "{errors:?}");
}

#[test]
fn the_report_names_the_expiry_bound_and_the_snapshots_expired() {
    let (report, errors) = expiry_over_stand_ins(
        "daily-expiry-report",
        OLD_SNAPSHOTS,
        "CASE WHEN versions = [1, 2] THEN 0 ELSE error('other versions') END",
        "0",
    );
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        report.metadata["snapshot_expiry_bound"],
        "2026-11-14T00:50:00.000000+00:00"
    );
    assert_eq!(report.metadata["snapshots_expired"], "1,2");
}

#[test]
fn the_clean_up_runs_on_a_night_with_nothing_to_expire() {
    let (report, errors) = expiry_over_stand_ins(
        "daily-expiry-nothing",
        "(1, CAST('2026-11-20 00:00:00+00' AS TIMESTAMPTZ))",
        "error('the expiry ran')",
        "error('the clean-up ran')",
    );
    assert_carried(&errors, "the clean-up ran");
    assert_eq!(
        report.metadata["snapshot_expiry_bound"],
        "2026-11-14T00:50:00.000000+00:00"
    );
    assert_eq!(report.metadata["snapshots_expired"], "");
}

#[test]
fn the_report_carries_a_failed_snapshot_expiry() {
    let (report, errors) = expiry_over_stand_ins(
        "daily-expiry-fails",
        OLD_SNAPSHOTS,
        "error('no expiry')",
        "0",
    );
    assert_carried(&errors, "no expiry");
    assert!(report.metadata.contains_key("snapshot_expiry_bound"));
    assert!(!report.metadata.contains_key("snapshots_expired"));
    // The deletions after it are still made.
    assert!(report.metadata.contains_key("files_deleted"));
}

#[test]
fn the_report_carries_a_failed_clean_up_and_still_names_what_expired() {
    let (report, errors) = expiry_over_stand_ins(
        "daily-expiry-clean-up-fails",
        OLD_SNAPSHOTS,
        "0",
        "error('no clean-up')",
    );
    assert_carried(&errors, "no clean-up");
    assert_eq!(report.metadata["snapshots_expired"], "1,2");
}

#[test]
fn keep_deletes_only_what_is_older_than_it() {
    // D24.2: at exactly 01:00 the hour 4 weeks before it starts exactly the keep
    // ago.
    let w = world("daily-expire-exact");
    let exact = FOUR_WEEKS_BEFORE_MIDNIGHT + 1;
    old_gold(&w, exact);
    old_gold(&w, exact - 1);
    assert_eq!(code(&go_at(&w, "2026-11-21T01:00:00Z", None)), 0);
    assert_eq!(
        count(
            &w,
            &format!(
                "SELECT count(*) FROM gold.item_hour WHERE hour_number(hour) = {}",
                h(exact).0
            )
        ),
        1
    );
    assert_eq!(
        count(
            &w,
            &format!(
                "SELECT count(*) FROM gold.item_hour WHERE hour_number(hour) = {}",
                h(exact - 1).0
            )
        ),
        0
    );
}

#[test]
fn daily_keeps_daily_gold_silver_and_meta() {
    // K1, R2, D24.3: with no keep set, old rows of `item_day`, `silver` and
    // `meta` are all kept.
    let w = world("daily-keep-forever");
    {
        let lake = w.open();
        lake.execute(
            &format!(
                "INSERT INTO gold.item_day VALUES (1, DATE '2025-01-01', 1, NULL, 1, 1, 1, 1, 24); \
                 INSERT INTO silver.event VALUES (CAST('2025-01-01 00:00:00+00' AS TIMESTAMPTZ), 1, \
                 'posted', 1, 1, 1, 'certain', 'EV-1', false, 1); \
                 INSERT INTO meta.gap VALUES ({}, CAST('2025-01-01 00:00:00+00' AS TIMESTAMPTZ), \
                 CAST('2025-01-02 00:00:00+00' AS TIMESTAMPTZ));",
                quoted(MARKET.as_str())
            ),
            "seeding old rows",
        )
        .unwrap();
    }
    assert_eq!(code(&go(&w)), 0);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM gold.item_day WHERE day = DATE '2025-01-01'"
        ),
        1
    );
    assert_eq!(count(&w, "SELECT count(*) FROM silver.event"), 1);
    assert_eq!(count(&w, "SELECT count(*) FROM meta.gap"), 1);
}

#[test]
fn keep_is_measured_by_the_hour_or_day_a_row_or_file_is_for() {
    // K1, D24: the daily and silver keeps are none today, so the deletion is
    // shown with keeps given. A day is past a keep when its midnight is.
    let w = World::new("daily-keeps-set");
    let lake = w.open();
    lake.execute(
        "INSERT INTO gold.item_day VALUES (1, DATE '2026-10-21', 1, NULL, 1, 1, 1, 1, 24), \
         (1, DATE '2026-10-22', 1, NULL, 1, 1, 1, 1, 24), (1, DATE '2026-10-23', 1, NULL, 1, 1, 1, 1, 24); \
         INSERT INTO silver.event VALUES \
         (CAST('2026-11-14 00:00:00+00' AS TIMESTAMPTZ), 1, 'posted', 1, 1, 1, 'certain', 'EV-1', false, 1), \
         (CAST('2026-11-14 01:00:00+00' AS TIMESTAMPTZ), 2, 'posted', 1, 1, 1, 'certain', 'EV-1', false, 1);",
        "seeding",
    )
    .unwrap();
    let keeps = Keeps {
        hourly: None,
        daily: Some(Duration::from_secs(30 * 86_400)),
        silver: Some(Duration::from_secs(7 * 86_400)),
    };
    // 2026-11-21 00:50: day 10-22 starts 30 days and 50 minutes ago; 10-23 less.
    let now = FakeClock::at(NOW).now();
    assert_eq!(expiry::delete_rows(&lake, now, &keeps).unwrap(), 3);
    let days: Vec<String> = lake
        .connection()
        .prepare("SELECT CAST(day AS VARCHAR) FROM gold.item_day ORDER BY day")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(days, ["2026-10-23"]);
    let events: i64 = lake
        .connection()
        .query_row("SELECT count(*) FROM silver.event", [], |r| r.get(0))
        .unwrap();
    assert_eq!(events, 1);
    // At exactly midnight, 10-22 starts exactly 30 days ago and stays.
    lake.execute(
        "INSERT INTO gold.item_day VALUES (1, DATE '2026-10-22', 1, NULL, 1, 1, 1, 1, 24);",
        "seeding",
    )
    .unwrap();
    let midnight = FakeClock::at("2026-11-21T00:00:00Z").now();
    assert_eq!(expiry::delete_rows(&lake, midnight, &keeps).unwrap(), 0);
}

#[test]
fn daily_deletes_export_hour_files_older_than_the_hourly_keep() {
    // K3, D24: an hour file past the keep goes, by the hour in its name; one
    // exactly the keep old and one within stay; a name that is no hour's stays.
    let w = world("daily-expire-export");
    let export = export::export_dir(&w.config.data_dir);
    let names = [
        "item_hour/2026-10-24T00.parquet",
        "item_hour/2026-10-24T01.parquet",
        "price_level_hour/2026-10-24T00.parquet",
        "price_level_hour/2026-10-24T01.parquet",
        "item_hour/notes.txt",
    ];
    for name in names {
        host_file(&w, &format!("export/{name}"), b"x");
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    let gone: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !export.join(n).exists())
        .collect();
    assert_eq!(
        gone,
        [
            "item_hour/2026-10-24T00.parquet",
            "price_level_hour/2026-10-24T00.parquet"
        ]
    );
    // The hours of the day just closed were exported and are kept.
    assert!(export.join("item_hour/2026-11-20T10.parquet").exists());
}

#[test]
fn daily_exits_3_when_a_step_after_the_close_fails_and_the_next_run_repeats_it() {
    // D29.6, DX, O54: a file that cannot be deleted is an error carried past,
    // with the day closed and the rest done.
    let mut w = world("daily-delete-fails");
    with_bucket(&mut w);
    let bucket = Bucket::default();
    let stuck = export::export_dir(&w.config.data_dir).join("item_hour/2026-10-01T00.parquet");
    fs::create_dir_all(stuck.join("inside")).unwrap();
    let report = go_at(&w, NOW, Some(&bucket));
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(
        report.errors[0].metadata["doing"],
        "deleting an export file"
    );
    assert_eq!(day_rows(&w).len(), 1);
    assert!(bucket.objects().contains(&"daily/item.parquet".to_owned()));

    fs::remove_dir_all(&stuck).unwrap();
    fs::write(&stuck, b"x").unwrap();
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(&bucket));
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!stuck.exists());
}

// ------------------------------------------------------ temporary files

#[test]
fn daily_keeps_a_tmp_a_running_job_may_still_write() {
    // At 00:50: a snapshot's temporary file is stale once its hour's retry
    // window has closed (:25 past the next hour) and the HTTP timeout, the
    // lock wait and the margin have passed; an item file's once its fetch's end
    // and the lock wait and the margin have. Files that are not temporary are
    // never touched.
    let w = world("daily-tmp");
    let stale = [
        "bronze/commodities/eu/2026-11-20T22.parquet.1-aa.tmp",
        "bronze/commodities/eu/2026-11-20T23.parquet.1-bb.tmp",
        "bronze/commodities/eu/junk.tmp",
        "bronze/items/2026-11-20T233000.parquet.9-dd.tmp",
    ];
    let left = [
        "bronze/commodities/eu/2026-11-21T00.parquet.1-cc.tmp",
        "bronze/items/2026-11-21T003600.parquet.9-ee.tmp",
        "bronze/commodities/eu/2026-11-20T22.parquet",
        "bronze/items/2026-11-20T233000.parquet",
    ];
    for name in stale.iter().chain(&left) {
        host_file(&w, name, b"x");
    }
    // A real item file where one is not temporary: it is read for the 404s.
    item_file(
        &w,
        "2026-11-20T233000",
        &[(9, "2026-11-20 23:30:00+00", 200, Some("{}"))],
    );
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    for name in stale {
        assert!(!w.config.data_dir.join(name).exists(), "{name}");
    }
    for name in left {
        assert!(w.config.data_dir.join(name).exists(), "{name}");
    }
    assert_eq!(report.metadata["temporary_files_removed"], "4");
}

#[test]
fn daily_removes_a_stale_tmp_only_after_its_works_end_the_lock_wait_and_the_margin() {
    // The window of hour 23:00 closes at 00:25, where a collect run may have
    // just written and not yet taken the lock: its request can time out at
    // 00:26, the lock wait runs to 00:36, and the temporary file margin
    // to 00:38. The rule is the settings', not these minutes.
    let w = world("daily-tmp-window");
    let name = "bronze/commodities/eu/2026-11-20T23.parquet.1-bb.tmp";
    host_file(&w, name, b"x");
    let stale_at = window_end(Hour(h(23).0))
        + ChronoDuration::from_std(HTTP_TIMEOUT_SNAPSHOT + LOCK_WAIT + TEMPORARY_FILE_MARGIN)
            .unwrap();
    assert_eq!(stale_at.to_rfc3339(), "2026-11-21T00:38:00+00:00");
    for early in ["2026-11-21T00:36:00Z", "2026-11-21T00:37:59Z"] {
        assert_eq!(code(&go_at(&w, early, None)), 0);
        assert!(w.config.data_dir.join(name).exists(), "{early}");
    }
    assert_eq!(code(&go_at(&w, "2026-11-21T00:38:01Z", None)), 0);
    assert!(!w.config.data_dir.join(name).exists());
}

#[test]
fn an_item_temporary_file_is_left_until_the_next_hourly_run_and_the_margin_are_past() {
    // A run started at 23:36 fetches until 00:25 (the lock wait before the
    // 00:35 hourly run), may wait the lock wait for the lock, and writes: the
    // temporary file margin after 00:35 is 00:37.
    let w = world("daily-tmp-items");
    let name = "bronze/items/2026-11-20T233600.parquet.9-dd.tmp";
    host_file(&w, name, b"x");
    assert_eq!(code(&go_at(&w, "2026-11-21T00:36:59Z", None)), 0);
    assert!(w.config.data_dir.join(name).exists());
    assert_eq!(code(&go_at(&w, "2026-11-21T00:37:01Z", None)), 0);
    assert!(!w.config.data_dir.join(name).exists());
}

// ----------------------------------------------------------- item retry

/// A bronze item file whose latest responses are a 404 for items 7 and 8, and a
/// 200 for 9.
fn items_that_answered_404(w: &World) {
    item_file(
        w,
        "2026-11-19T103600",
        &[
            (7, "2026-11-19 10:36:00+00", 404, None),
            (8, "2026-11-19 10:36:00+00", 404, None),
            (
                9,
                "2026-11-19 10:36:00+00",
                200,
                Some(r#"{"id":9,"name":"Nine"}"#),
            ),
        ],
    );
}

/// A Blizzard that gives a token, and answers each item as `answers` says.
fn blizzard(answers: &[(u32, ResponseTemplate)]) -> Stub {
    let stub = Stub::new();
    stub.token_ok(10);
    for (id, answer) in answers {
        stub.mount(
            Mock::given(method("GET"))
                .and(path(format!("/data/wow/item/{id}")))
                .and(query_param("namespace", "static-eu"))
                .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
                .respond_with(answer.clone()),
        );
    }
    stub
}

fn item_requests(stub: &Stub) -> Vec<String> {
    let mut paths: Vec<String> = stub
        .runtime
        .block_on(stub.server.received_requests())
        .unwrap()
        .iter()
        .filter(|r| r.url.path().starts_with("/data/wow/item/"))
        .map(|r| r.url.path().to_owned())
        .collect();
    paths.sort();
    paths
}

fn go_with(w: &World, stub: &Stub, now: &str) -> Report {
    run_with(
        &w.config,
        &FakeClock::at(now),
        stub.endpoints(),
        &w.backend(),
        None,
    )
}

fn world_with_secret(name: &str) -> World {
    let mut w = world(name);
    w.config.blizzard_client_secret = Secret::new(SECRET);
    w
}

#[test]
fn daily_asks_again_for_items_whose_latest_response_is_404() {
    // K4, D14.8, S54: items 7 and 8 are asked and 9, which has a response, is
    // not; 7 answers 200, which is its latest response now, 8 is a 404 again.
    let w = world_with_secret("daily-items-again");
    items_that_answered_404(&w);
    let stub = blizzard(&[
        (
            7,
            ResponseTemplate::new(200).set_body_string(r#"{"id":7,"name":"Seven"}"#),
        ),
        (8, ResponseTemplate::new(404)),
    ]);
    let report = go_with(&w, &stub, NOW);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(
        item_requests(&stub),
        ["/data/wow/item/7", "/data/wow/item/8"]
    );
    assert_eq!(report.metadata["items_asked_again"], "2");
    let again = crate::items::ids_not_found(&w.config.data_dir).unwrap();
    assert_eq!(again, [crate::types::ItemId(8)]);
}

#[test]
fn daily_exits_0_when_an_item_answers_404_again() {
    // D14.9, D29.8, O47: a 404 is data. It is recorded, so the item is asked
    // again by the next `dp daily` and no sooner.
    let w = world_with_secret("daily-items-404");
    items_that_answered_404(&w);
    let stub = blizzard(&[
        (7, ResponseTemplate::new(404)),
        (8, ResponseTemplate::new(404)),
    ]);
    let report = go_with(&w, &stub, NOW);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(report.errors.is_empty());
    assert_eq!(
        crate::items::ids_not_found(&w.config.data_dir).unwrap(),
        [crate::types::ItemId(7), crate::types::ItemId(8)]
    );
}

#[test]
fn daily_exits_3_when_an_item_retry_fails_and_the_next_run_repeats_it() {
    // D29.7, DX, O54: Blizzard failing is a step's failure; the day is closed
    // and the item is still a 404 for the next run.
    let w = world_with_secret("daily-items-fail");
    items_that_answered_404(&w);
    let stub = blizzard(&[
        (7, ResponseTemplate::new(500)),
        (8, ResponseTemplate::new(500)),
    ]);
    let report = go_with(&w, &stub, NOW);
    assert_eq!(code(&report), 3, "{report:?}");
    assert_eq!(day_rows(&w).len(), 1);
    assert_eq!(
        crate::items::ids_not_found(&w.config.data_dir)
            .unwrap()
            .len(),
        2
    );

    let stub = blizzard(&[
        (7, ResponseTemplate::new(200).set_body_string(r#"{"id":7}"#)),
        (8, ResponseTemplate::new(200).set_body_string(r#"{"id":8}"#)),
    ]);
    let report = go_with(&w, &stub, "2026-11-21T00:55:00Z");
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(
        crate::items::ids_not_found(&w.config.data_dir)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_item_that_answers_200_on_the_retry_is_pushed_the_next_night_not_that_one() {
    // The push runs before the items are asked again, so the file the retry
    // writes is not in this night's push and is not recorded as pushed; the
    // next night pushes it.
    let mut w = world_with_secret("daily-items-then-push");
    with_bucket(&mut w);
    items_that_answered_404(&w);
    let stub = blizzard(&[
        (
            7,
            ResponseTemplate::new(200).set_body_string(r#"{"id":7,"name":"Seven"}"#),
        ),
        (8, ResponseTemplate::new(404)),
    ]);
    let bucket = Bucket::default();
    let report = run_with(
        &w.config,
        &FakeClock::at(NOW),
        stub.endpoints(),
        &w.backend(),
        Some(&bucket),
    );
    assert_eq!(code(&report), 0, "{report:?}");
    let on_host = push::bronze_files(&w.config.data_dir).unwrap();
    let fetched: Vec<&String> = on_host
        .iter()
        .filter(|f| f.starts_with("bronze/items/2026-11-21"))
        .collect();
    assert_eq!(fetched.len(), 1, "{on_host:?}");
    let fetched = fetched[0].clone();
    assert!(
        !bucket.objects().contains(&fetched),
        "{:?}",
        bucket.objects()
    );
    assert!(
        !push::pushed(&w.config.data_dir, "bucket")
            .unwrap()
            .contains(&fetched)
    );

    {
        let lake = w.open();
        flat(&lake, 24..48, false);
    }
    let report = run_with(
        &w.config,
        &FakeClock::at("2026-11-22T00:50:00Z"),
        stub.endpoints(),
        &w.backend(),
        Some(&bucket),
    );
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(
        bucket.objects().contains(&fetched),
        "{:?}",
        bucket.objects()
    );
    assert!(
        push::pushed(&w.config.data_dir, "bucket")
            .unwrap()
            .contains(&fetched)
    );
}

#[test]
fn no_item_asked_again_where_none_answered_404() {
    let w = world_with_secret("daily-items-none");
    item_file(
        &w,
        "2026-11-19T103600",
        &[(9, "2026-11-19 10:36:00+00", 200, Some(r#"{"id":9}"#))],
    );
    let stub = blizzard(&[]);
    assert_eq!(code(&go_with(&w, &stub, NOW)), 0);
    assert!(item_requests(&stub).is_empty());
}

// ----------------------------------------------------- through the transport

#[test]
fn daily_pushes_through_the_bucket_transport_and_never_names_the_access() {
    // BK, O42: HTTPS `PUT`s to the bucket's address, the access in no report.
    let mut w = world("daily-par");
    host_file(&w, KEPT_SNAPSHOT, b"snapshot");
    let stub = Stub::new();
    stub.mount(
        Mock::given(method("PUT"))
            .and(path_regex(r"^/p/par-secret/o/.*"))
            .respond_with(ResponseTemplate::new(200)),
    );
    w.config.bucket = Some("bucket".to_owned());
    w.config.bucket_access = Some(Secret::new(format!(
        "{}/p/par-secret/o/",
        stub.server.uri()
    )));
    let par = transport::from_config(&w.config).unwrap();
    let report = go_at(&w, NOW, Some(par.as_ref()));
    assert_eq!(code(&report), 0, "{report:?}");
    let puts: Vec<String> = stub
        .runtime
        .block_on(stub.server.received_requests())
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "PUT")
        .map(|r| r.url.path().to_owned())
        .collect();
    assert_eq!(
        puts,
        [
            "/p/par-secret/o/daily/item_day.parquet",
            "/p/par-secret/o/daily/item.parquet",
            "/p/par-secret/o/daily/refresh_move.parquet",
            "/p/par-secret/o/bronze/commodities/eu/2026-11-20T10.parquet",
        ]
    );
    assert!(!format!("{report:?}").contains("par-secret"));

    // A refusal does not name it either.
    stub.runtime.block_on(stub.server.reset());
    stub.mount(Mock::given(method("PUT")).respond_with(ResponseTemplate::new(403)));
    let report = go_at(&w, "2026-11-21T00:55:00Z", Some(par.as_ref()));
    assert_eq!(code(&report), 3, "{report:?}");
    assert!(!format!("{report:?}").contains("par-secret"));
}

#[test]
fn bucket_access_url_never_appears_in_logs_bronze_or_the_export() {
    // SEC, D33.9, O44: the bucket's pre-authenticated URL is a secret read from
    // its file. Pushed to, refused by and failing, the bucket leaves it in no
    // log line, no report, no file of bronze or the export, and not the record
    // of what was pushed.
    let secret = "par-secret";
    let mut w = world("daily-par-never");
    let snapshot = host_file(&w, KEPT_SNAPSHOT, b"");
    // A real Parquet file, so the scan can read its rows.
    Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!(
            "COPY (SELECT 1 AS id) TO {} (FORMAT parquet)",
            quoted(&snapshot.to_string_lossy())
        ))
        .unwrap();
    let stub = Stub::new();
    stub.mount(
        Mock::given(method("PUT"))
            .and(path_regex(r"^/p/par-secret/o/daily/item\.parquet$"))
            .respond_with(ResponseTemplate::new(503)),
    );
    stub.mount(
        Mock::given(method("PUT"))
            .and(path_regex(r"^/p/par-secret/o/bronze/.*"))
            .respond_with(ResponseTemplate::new(500)),
    );
    stub.mount(Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)));
    w.config.bucket = Some("bucket".to_owned());
    w.config.bucket_access = Some(Secret::new(format!("{}/p/{secret}/o/", stub.server.uri())));
    let par = transport::from_config(&w.config).unwrap();
    let mut seen = String::new();
    for now in [NOW, "2026-11-21T00:55:00Z"] {
        let (report, log) = logging(|| {
            let report = go_at(&w, now, Some(par.as_ref()));
            report.log();
            report
        });
        seen.push_str(&format!("{report:?}\n{log}"));
    }
    let puts = stub
        .runtime
        .block_on(stub.server.received_requests())
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "PUT")
        .count();
    assert!(puts >= 3, "the bucket was used: {puts}");
    assert!(seen.contains("BUCKET"), "the failures were logged: {seen}");
    let address = stub.server.uri();
    for hidden in [secret, address.as_str()] {
        assert!(!seen.contains(hidden), "{hidden} in a report or the log");
        for folder in ["bronze", "export", "state"] {
            assert_eq!(
                files_holding(&w.config.data_dir.join(folder), hidden),
                Vec::<PathBuf>::new(),
                "{hidden} in {folder}"
            );
        }
    }
    // The scan finds what is there.
    assert!(!files_holding(&w.config.data_dir.join("state"), "bucket").is_empty());
}

// ------------------------------------------------------------ the retries

/// A report exiting `75`, as a lock held past the wait does.
fn blip() -> Report {
    Report::fatal(ErrorType::TechnicalBlip, "LOCK_WAIT_EXPIRED", "Held.")
}

/// Runs `retrying` from `start`, each attempt taking `lasting` of the clock and
/// answering with the next of `answers`; returns the report, the clock times
/// the attempts started at and the waits.
fn retried(
    start: &str,
    lasting: Duration,
    answers: Vec<Report>,
) -> (Report, Vec<String>, Vec<Duration>) {
    let clock = FakeClock::at(start);
    let mut answers = answers.into_iter();
    let mut starts = Vec::new();
    let report = retrying(&clock, &mut || {
        starts.push(clock.now().format("%H:%M").to_string());
        clock.sleep(lasting);
        answers
            .next()
            .expect("an attempt more than the test expected")
    });
    // The attempts' own time is not a retry wait.
    let waits = clock
        .slept()
        .into_iter()
        .filter(|d| *d != lasting)
        .collect();
    (report, starts, waits)
}

#[test]
fn daily_retries_itself_after_75_every_15_minutes_from_the_end_of_an_attempt() {
    // The attempt at 00:50 ends at 01:00 (10 minutes of lock wait), so the next
    // starts at 01:15, and so on every 25 minutes.
    let answers = (0..4).map(|_| blip()).chain([Report::ok()]).collect();
    let (report, starts, waits) = retried("2026-11-21T00:50:00Z", LOCK_WAIT, answers);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(starts, ["00:50", "01:15", "01:40", "02:05", "02:30"]);
    assert_eq!(waits, vec![DAILY_RETRY_INTERVAL; 4]);
}

#[test]
fn daily_starts_no_attempt_at_or_after_03_00() {
    // Attempts take no time here, so they start every 15 minutes: 02:50 is the
    // last, because the next would start at 03:05.
    let answers = (0..20).map(|_| blip()).collect();
    let (report, starts, _) = retried("2026-11-21T00:50:00Z", Duration::ZERO, answers);
    assert_eq!(starts.last().map(String::as_str), Some("02:50"));
    // Where the next would start at 03:00 exactly, that is the end: not before.
    let (_, starts, _) = retried(
        "2026-11-21T00:45:00Z",
        Duration::ZERO,
        (0..20).map(|_| blip()).collect(),
    );
    assert_eq!(starts.last().map(String::as_str), Some("02:45"));
    assert_eq!(
        code(&report),
        75,
        "the honest status at the end: {report:?}"
    );
}

#[test]
fn daily_ends_with_the_last_attempts_status() {
    let (report, starts, waits) = retried(
        "2026-11-21T00:50:00Z",
        Duration::ZERO,
        vec![blip(), Report::ok()],
    );
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(starts, ["00:50", "01:05"]);
    assert_eq!(waits, [DAILY_RETRY_INTERVAL]);
}

#[test]
fn daily_does_not_retry_after_2_3_or_70() {
    for report in [
        Report::fatal(ErrorType::TechnicalFundamental, "DISK_FULL", "Full."),
        Report::fatal(ErrorType::Unexpected, "BOOM", "Boom."),
        Report::error(ErrorType::TechnicalBlip, "PUSH_FAILED", "Push."),
    ] {
        let want = code(&report);
        let (got, starts, waits) = retried("2026-11-21T00:50:00Z", Duration::ZERO, vec![report]);
        assert_eq!(code(&got), want);
        assert_eq!(starts.len(), 1);
        assert!(waits.is_empty());
    }
}

#[test]
fn daily_started_after_the_retries_end_makes_one_attempt() {
    // A persistent timer's catch-up at 04:00.
    let (report, starts, waits) = retried("2026-11-21T04:00:00Z", Duration::ZERO, vec![blip()]);
    assert_eq!(code(&report), 75, "{report:?}");
    assert_eq!(starts, ["04:00"]);
    assert!(waits.is_empty());
}

/// A clock that, at each retry wait, tries the lock and notes whether it was
/// free.
struct ChecksTheLock<'a> {
    inner: FakeClock,
    lock_file: &'a Path,
    free: RefCell<Vec<bool>>,
}

impl Clock for ChecksTheLock<'_> {
    fn now(&self) -> DateTime<Utc> {
        self.inner.now()
    }

    fn sleep(&self, duration: Duration) {
        if duration == DAILY_RETRY_INTERVAL {
            let free = lock::acquire(self.lock_file, Duration::ZERO, &self.inner).is_ok();
            self.free.borrow_mut().push(free);
        }
        self.inner.sleep(duration);
    }
}

#[test]
fn the_lock_is_free_while_daily_waits_to_retry() {
    // 23:00 is not processed, so every attempt exits 75 (DAY_NOT_CLOSABLE) after
    // taking the lock; between attempts nobody holds it.
    let w = world("daily-retry-lock");
    let lake = w.open();
    lake.execute(
        &format!(
            "DELETE FROM meta.processed WHERE hour = {0}; DELETE FROM gold.item_hour WHERE hour = {0};",
            at(23)
        ),
        "taking 23:00 away",
    )
    .unwrap();
    drop(lake);
    let clock = ChecksTheLock {
        inner: FakeClock::at(NOW),
        lock_file: &w.config.lock_file,
        free: RefCell::new(Vec::new()),
    };
    let report = run_retrying(&w, &clock);
    assert_eq!(code(&report), 75, "{report:?}");
    assert_eq!(report.reason, "DAY_NOT_CLOSABLE");
    let free = clock.free.borrow();
    assert!(free.len() > 1, "{free:?}");
    assert!(free.iter().all(|free| *free), "{free:?}");
}

fn run_retrying(w: &World, clock: &dyn Clock) -> Report {
    retrying(clock, &mut || {
        run_with(&w.config, clock, nowhere(), &w.backend(), None)
    })
}

// ------------------------------------------------- the guards (5.3.7)

// Guard 1: a refused attempt exits at once (the jobs' table), changing nothing.
#[test]
fn guard_1_a_refused_attempt_exits_at_once_and_closes_nothing() {
    let dir = std::env::temp_dir().join(format!("dp-daily-guard1-{}", std::process::id()));
    for (what, run, reason, exit) in crate::guard::fixture::refusals(&dir) {
        let mut w = world("daily-guard-1");
        w.config.run = run;
        let clock = FakeClock::at(NOW);
        let report = run_with(&w.config, &clock, nowhere(), &w.backend(), None);
        assert_eq!(report.reason, reason, "{what}");
        assert_eq!(exit_status(&report), exit, "{what}");
        assert!(clock.slept().is_empty(), "{what}: one attempt, no wait");
        assert!(
            !report.metadata.contains_key("days_closed"),
            "{what}: nothing was closed"
        );
        assert!(
            lock::acquire(&w.config.lock_file, Duration::ZERO, &clock).is_ok(),
            "{what}: the lock is released"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// The jobs' table: "its retry checks again at each attempt". The deploy ends
// after the first retry interval, and the second attempt runs the day.
#[test]
fn guard_1_a_retry_reads_the_state_again_and_goes_on_when_the_deploy_has_ended() {
    let w = world("daily-guard-1-retry");
    crate::guard::fixture::set_state(&w.config.run, "changing: deploy 7");
    let clock = crate::guard::fixture::DeployEnds::new(NOW, &w.config.run, 1, "finished");
    let report = run_retrying(&w, &clock);
    // The attempts after the deploy ended may be too late to close for another reason: the state is what this reads.
    assert!(
        report.metadata["attempts"].parse::<u32>().unwrap() >= 2,
        "{report:?}"
    );
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(clock.inner.slept()[0], DAILY_RETRY_INTERVAL);
}

#[test]
fn guard_1_a_state_that_lasts_is_retried_until_the_retries_end() {
    let w = world("daily-guard-1-lasts");
    crate::guard::fixture::set_state(&w.config.run, "changing: deploy 7");
    let clock = FakeClock::at(NOW);
    let report = run_retrying(&w, &clock);
    assert_eq!(report.reason, "DEPLOY_CHANGING");
    assert_eq!(code(&report), 75);
    let attempts: usize = report.metadata["attempts"].parse().unwrap();
    assert!(attempts > 1, "{report:?}");
    assert_eq!(clock.slept().len(), attempts - 1);
}

// "`dp daily`'s retry stops on that error, so the daily's process ends".
#[test]
fn guard_1_image_changed_ends_the_process_with_one_attempt_and_no_wait() {
    let mut w = world("daily-image-changed");
    w.config.run =
        crate::guard::fixture::mounted(&w.dir, "finished", Some("registry.invalid/dp@sha256:bbbb"));
    let clock = FakeClock::at(NOW);
    let report = run_retrying(&w, &clock);
    assert_eq!(report.reason, "IMAGE_CHANGED");
    assert_eq!(code(&report), 75);
    assert_eq!(report.metadata["attempts"], "1");
    assert!(clock.slept().is_empty());
}

#[test]
fn a_75_that_is_not_image_changed_is_retried_as_before() {
    let clock = FakeClock::at(NOW);
    let mut calls = 0;
    let report = retrying(&clock, &mut || {
        calls += 1;
        Report::fatal(ErrorType::TechnicalBlip, "LOCK_WAIT_EXPIRED", "held")
    });
    assert!(calls > 1);
    assert_eq!(report.reason, "LOCK_WAIT_EXPIRED");
    let mut calls = 0;
    let report = retrying(&FakeClock::at(NOW), &mut || {
        calls += 1;
        Report::fatal(ErrorType::TechnicalBlip, IMAGE_CHANGED, "moved")
    });
    assert_eq!(calls, 1);
    assert_eq!(report.reason, IMAGE_CHANGED);
}

// "a restarted `dp daily` makes one attempt": `dp-run` sets `DP_RESTARTED`.
#[test]
fn guard_1_a_restarted_daily_makes_one_attempt_where_a_first_start_retries() {
    let mut w = world("daily-restarted");
    crate::guard::fixture::set_state(&w.config.run, "changing: deploy 7");
    let clock = FakeClock::at(NOW);
    let first = run(&w.config, &clock, nowhere());
    assert!(first.metadata["attempts"].parse::<u32>().unwrap() > 1);

    w.config.restarted = true;
    let clock = FakeClock::at(NOW);
    let again = run(&w.config, &clock, nowhere());
    assert_eq!(again.reason, "DEPLOY_CHANGING");
    assert_eq!(again.metadata["attempts"], "1");
    assert!(clock.slept().is_empty());
}

// Guard 2.
#[test]
fn guard_2_a_daily_does_not_migrate_a_lake_behind_its_image() {
    let w = World::unmigrated("daily-guard-2");
    w.open_unmigrated()
        .migrate_first(2, chrono::Utc::now())
        .unwrap();
    let report = go(&w);
    assert_eq!(report.reason, "LAKE_NOT_AT_IMAGE_LEVEL", "{report:#?}");
    assert_eq!(code(&report), 2);
    assert_eq!(
        w.open_unmigrated().level().unwrap(),
        crate::lake::Level::Behind
    );
}

// ------------------------------------------- the close that cannot finish

/// What an attempt must have left before its deadline to close: the day close
/// bound and the after-close allowance.
fn needed() -> Duration {
    DAY_CLOSE_BOUND + DAILY_AFTER_CLOSE_ALLOWANCE
}

#[test]
fn daily_attempt_after_its_deadline_closes_nothing() {
    // The lock is taken at 01:27: the deadline, the lock wait before the 01:35
    // hourly run, was 01:25.
    let w = world("daily-too-late");
    let clock = FakeClock::at("2026-11-21T01:27:00Z");
    let report = run_with(&w.config, &clock, nowhere(), &w.backend(), None);
    assert_eq!(code(&report), 75, "{report:?}");
    assert_eq!(report.reason, "DAILY_TOO_LATE_TO_CLOSE");
    assert!(day_rows(&w).is_empty());
    assert_eq!(
        count(&w, "SELECT count(*) FROM meta.day_closed"),
        0,
        "nothing is closed"
    );
    assert!(clock.slept().is_empty());
    // The lock is released: another job takes it at once.
    assert!(lock::acquire(&w.config.lock_file, Duration::ZERO, &clock).is_ok());
}

/// An attempt that takes the lock `left` before the deadline, 01:25: whether
/// it closed the day, and its exit.
fn attempt_with_left(name: &str, left: Duration) -> (bool, u8) {
    let ends: DateTime<Utc> = "2026-11-21T01:25:00Z".parse().unwrap();
    let w = world(name);
    let started = ends - ChronoDuration::from_std(left).unwrap();
    let report = go_at(&w, &started.to_rfc3339(), None);
    (day_rows(&w).len() == 1, code(&report))
}

#[test]
fn daily_attempt_with_25_minutes_before_its_deadline_closes() {
    // DX, DL: the close bound and the allowance, 25 minutes, is what an
    // attempt needs. Exactly that closes, as does more.
    assert_eq!(
        attempt_with_left("daily-edge-over", needed() + secs(1)),
        (true, 0)
    );
    assert_eq!(attempt_with_left("daily-edge-exact", needed()), (true, 0));
    // 00:52 has 33 minutes left before the deadline.
    let w = world("daily-too-late-timer");
    assert_eq!(code(&go_at(&w, "2026-11-21T00:52:00Z", None)), 0);
    assert_eq!(day_rows(&w).len(), 1);
}

#[test]
fn daily_attempt_with_less_than_25_minutes_closes_nothing_and_exits_75() {
    // A second less than what is needed closes nothing and exits 75.
    assert_eq!(
        attempt_with_left("daily-edge-under", needed() - secs(1)),
        (false, 75)
    );
}

#[test]
fn an_attempt_too_late_to_close_is_retried_and_closes_when_there_is_time() {
    // Started at 01:27: no close, then 15 minutes on, at 01:42, the deadline is
    // 02:25 and the day is closed, once.
    let w = world("daily-too-late-retried");
    let clock = FakeClock::at("2026-11-21T01:27:00Z");
    let report = run_retrying(&w, &clock);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(report.metadata["attempts"], "2");
    assert_eq!(clock.slept(), [DAILY_RETRY_INTERVAL]);
    assert_eq!(day_rows(&w).len(), 1);
}

// ------------------------------------------------- the retries' own end

#[test]
fn daily_starts_no_attempt_after_the_retries_span_from_its_start() {
    // 00:10 plus the retries span, 130 minutes, is 02:20, before 03:00: attempts
    // every 15 minutes, the last at 02:10, since the next would be at 02:25.
    let answers = (0..20).map(|_| blip()).collect();
    let (_, starts, _) = retried("2026-11-21T00:10:00Z", Duration::ZERO, answers);
    assert_eq!(starts.first().map(String::as_str), Some("00:10"));
    assert_eq!(starts.last().map(String::as_str), Some("02:10"));
    // Started at the timer's own time, the end is 03:00, which is the span too.
    assert_eq!(
        retries_end("2026-11-21T00:50:00Z".parse().unwrap()).to_rfc3339(),
        "2026-11-21T03:00:00+00:00"
    );
    // Started late enough that 03:00 is the nearer end.
    assert_eq!(
        retries_end("2026-11-21T02:30:00Z".parse().unwrap()).to_rfc3339(),
        "2026-11-21T03:00:00+00:00"
    );
}

#[test]
fn the_report_says_how_many_attempts_were_made() {
    let answers = vec![blip(), blip(), Report::ok()];
    let (report, _, _) = retried("2026-11-21T00:50:00Z", Duration::ZERO, answers);
    assert_eq!(report.metadata["attempts"], "3");
    let (report, _, _) = retried("2026-11-21T04:00:00Z", Duration::ZERO, vec![blip()]);
    assert_eq!(report.metadata["attempts"], "1");
}

// ------------------------------------------------------------- the timings

#[test]
fn daily_reports_attempts_and_its_step_seconds() {
    // Each step's time is on the report, in seconds: the close, and the bucket's
    // puts, which take 7 seconds each, are what the push took.
    let mut w = world_with_secret("daily-timings");
    with_bucket(&mut w);
    items_that_answered_404(&w);
    let stub = blizzard(&[
        (7, ResponseTemplate::new(404)),
        (8, ResponseTemplate::new(404)),
    ]);
    let bucket = Bucket::default();
    let clock = std::rc::Rc::new(FakeClock::at(NOW));
    bucket.taking(&clock, secs(7));
    let report = go_slow(&w, &clock, stub.endpoints(), Some(&bucket), secs(4));
    assert_eq!(code(&report), 0, "{report:?}");
    for step in [
        "close",
        "export",
        "push",
        "expiry",
        "temporary",
        "items_retry",
    ] {
        assert!(
            report.metadata.contains_key(&format!("{step}_seconds")),
            "{step}: {report:?}"
        );
    }
    assert_eq!(report.metadata["close_seconds"], "4.0");
    let pushed: f64 = report.metadata["push_seconds"].parse().unwrap();
    assert!(pushed >= 14.0, "{pushed}");
    assert_eq!(
        report.metadata["push_seconds"],
        crate::bound::seconds(secs(7) * u32::try_from(bucket.attempts.borrow().len()).unwrap())
    );
}

#[test]
fn a_run_that_failed_after_the_close_still_has_the_timings() {
    let w = world("daily-timings-failed");
    let report = run_hooked(
        &w.config,
        &FakeClock::at(NOW),
        nowhere(),
        &w.backend(),
        None,
        &|| Ok(()),
        &|_, _, _| Err(io_failure(&io::Error::other("no"), "writing")),
    );
    assert_eq!(code(&report), 3, "{report:?}");
    assert!(report.metadata.contains_key("close_seconds"), "{report:?}");
    assert!(report.metadata.contains_key("export_seconds"), "{report:?}");
}

// ----------------------------------------------------- the spill folders

/// Makes a spill folder under the data folder, last touched `age` before `now`.
fn spill_folder(w: &World, name: &str, now: DateTime<Utc>, age: Duration) -> PathBuf {
    let folder = crate::lake::scratch_dir(&w.config.data_dir).join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("duckdb_temp_storage-1.tmp"), b"spilled").unwrap();
    let touched = std::time::SystemTime::from(now - ChronoDuration::from_std(age).unwrap());
    fs::File::open(&folder)
        .unwrap()
        .set_modified(touched)
        .unwrap();
    folder
}

/// Puts a lock file in a spill folder and makes the folder as old as it was:
/// a new file changes a folder's age.
fn lock_file(folder: &Path, now: DateTime<Utc>, age: Duration) -> fs::File {
    let lock = fs::File::create(folder.join(crate::adhoc::SESSION_LOCK)).unwrap();
    let touched = std::time::SystemTime::from(now - ChronoDuration::from_std(age).unwrap());
    fs::File::open(folder)
        .unwrap()
        .set_modified(touched)
        .unwrap();
    lock
}

/// A world with the three spill folders a night can find: two untouched for
/// longer than a job lives (one named for this process's own pid beside another
/// container's) and one touched since.
fn spill_folders(name: &str) -> (World, [std::path::PathBuf; 3]) {
    let w = world(name);
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let stale_age = DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN;
    let dead = spill_folder(&w, "1-0123456789abcdef", now, stale_age + secs(1));
    let other_container = spill_folder(
        &w,
        &format!("{}-fedcba9876543210", std::process::id()),
        now,
        stale_age + secs(1),
    );
    let live = spill_folder(&w, "1-aaaaaaaaaaaaaaaa", now, stale_age - secs(1));
    (w, [dead, other_container, live])
}

#[test]
fn daily_removes_a_spill_folder_untouched_for_the_run_time_limit_and_margin() {
    // No job lives longer than the daily run time limit, so a folder untouched
    // for that and the temporary file margin is a dead run's, whatever pid its
    // name has: the pid of another container means nothing here.
    let (w, [dead, other_container, _]) = spill_folders("daily-spill");
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!dead.exists());
    assert!(!other_container.exists());
    assert_eq!(report.metadata["spill_folders_removed"], "2");
}

#[test]
fn daily_removes_a_stale_temporary_file_of_the_refused_record_and_keeps_a_young_one() {
    let w = world("daily-refused-tmp");
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let state = w.config.data_dir.join("state");
    fs::create_dir_all(&state).unwrap();
    let old = state.join("snapshot-refused.json.1-0123456789abcdef.tmp");
    let young = state.join("snapshot-refused.json.2-0123456789abcdef.tmp");
    let record = state.join("snapshot-refused.json");
    let other = state.join("blizzard-token.json.tmp");
    for (file, age) in [
        (&old, DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN + secs(1)),
        (&young, secs(1)),
        (
            &record,
            DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN + secs(1),
        ),
        (
            &other,
            DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN + secs(1),
        ),
    ] {
        fs::write(file, b"x").unwrap();
        let touched = std::time::SystemTime::from(now - ChronoDuration::from_std(age).unwrap());
        fs::File::open(file).unwrap().set_modified(touched).unwrap();
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!old.exists());
    assert!(young.exists());
    assert!(record.exists(), "the record itself is never swept");
    assert!(other.exists(), "only the record's temporaries are");
}

#[test]
fn daily_refreshes_the_ad_hoc_copy_after_its_expiry_and_a_failed_copy_only_warns() {
    let w = world("daily-adhoc-copy");
    fs::create_dir_all(w.config.data_dir.join("lake")).unwrap();
    fs::write(w.config.data_dir.join("lake/catalog.sqlite"), "catalog").unwrap();
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(report.metadata.contains_key("adhoc_seconds"), "{report:?}");
    assert_eq!(
        fs::read_to_string(crate::adhoc::copy_path(&w.config.data_dir)).unwrap(),
        "catalog"
    );

    let w = world("daily-adhoc-copy-fails");
    fs::create_dir_all(w.config.data_dir.join("lake")).unwrap();
    fs::write(w.config.data_dir.join("lake/catalog.sqlite"), "catalog").unwrap();
    fs::write(w.config.data_dir.join("lake/adhoc"), "a file").unwrap();
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert_eq!(
        report.metadata["warnings"], "ADHOC_COPY_FAILED",
        "{report:?}"
    );
}

#[test]
fn daily_removes_a_stale_temporary_file_of_the_ad_hoc_copy_and_keeps_the_copy() {
    let w = world("daily-adhoc-tmp");
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let folder = crate::adhoc::folder(&w.config.data_dir);
    fs::create_dir_all(&folder).unwrap();
    let old = folder.join("catalog.sqlite.1-0123456789abcdef.tmp");
    let young = folder.join("catalog.sqlite.2-0123456789abcdef.tmp");
    let copy = folder.join("catalog.sqlite");
    let stale = DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN + secs(1);
    for (file, age) in [(&old, stale), (&young, secs(1)), (&copy, stale)] {
        fs::write(file, b"x").unwrap();
        let touched = std::time::SystemTime::from(now - ChronoDuration::from_std(age).unwrap());
        fs::File::open(file).unwrap().set_modified(touched).unwrap();
    }
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!old.exists());
    assert!(young.exists());
    assert!(copy.exists(), "the copy itself is never swept");
}

#[test]
fn daily_removes_an_ad_hoc_sessions_spill_folder_a_kill_left_and_keeps_a_live_ones() {
    // `dp-adhoc` makes `adhoc-XXXXXX` under the jobs' spill root; the sweep
    // tells it by age as any spill folder.
    let w = world("daily-adhoc-spill");
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let stale_age = DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN;
    let dead = spill_folder(&w, "adhoc-aB3dE9", now, stale_age + secs(1));
    let live = spill_folder(&w, "adhoc-zZ9yX8", now, stale_age - secs(1));
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!dead.exists());
    assert!(live.exists());
    assert_eq!(report.metadata["spill_folders_removed"], "1");
}

#[test]
fn a_stale_ad_hoc_folder_is_kept_while_its_lock_is_held_and_removed_once_it_is_free() {
    // A session that does not spill keeps its folder's age at its start, so a
    // stale one may be running: `dp-adhoc` holds a lock on its file.
    let w = world("daily-adhoc-lock");
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let stale_age = DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN;
    let session = spill_folder(&w, "adhoc-aB3dE9", now, stale_age + secs(1));
    let job = spill_folder(&w, "1-0123456789abcdef", now, stale_age + secs(1));
    let lock = lock_file(&session, now, stale_age + secs(1));
    lock.lock_shared().unwrap();
    // A stale folder with a lock file nobody holds is a crash's.
    let crashed = spill_folder(&w, "adhoc-cRaSh1", now, stale_age + secs(1));
    drop(lock_file(&crashed, now, stale_age + secs(1)));

    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(session.exists(), "a held lock spares the session's folder");
    assert!(!job.exists(), "a job's folder is told by its age alone");
    assert!(!crashed.exists(), "a free lock is a crash's folder");
    assert_eq!(report.metadata["spill_folders_removed"], "2");
    assert_eq!(report.metadata["spill_folders_in_use"], "1");

    // The session ends: its lock is released, and the folder, still stale, goes.
    drop(lock);
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(!session.exists());
    assert_eq!(report.metadata["spill_folders_in_use"], "0");
}

#[test]
fn the_sweep_reads_the_ad_hoc_spill_folder_beside_the_data_folders() {
    // The ad hoc spill filesystem's folder for the environment is mounted in
    // `dp daily`'s container apart from the data folder (T22): a stale session
    // folder there goes where its lock is free, and one a session holds stays.
    let w = world("daily-adhoc-mounted");
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let stale_age = DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN;
    let mounted = w.config.data_dir.join("mounted-adhoc-spill");
    let make = |name: &str| {
        let folder = mounted.join(name);
        fs::create_dir_all(&folder).unwrap();
        folder
    };
    let age = |folder: &Path| {
        fs::File::open(folder)
            .unwrap()
            .set_modified(std::time::SystemTime::from(
                now - ChronoDuration::from_std(stale_age + secs(1)).unwrap(),
            ))
            .unwrap();
    };
    let crashed = make("adhoc-cRaSh1");
    drop(fs::File::create(crashed.join(crate::adhoc::SESSION_LOCK)).unwrap());
    age(&crashed);
    let running = make("adhoc-ruNnIn");
    let lock = fs::File::create(running.join(crate::adhoc::SESSION_LOCK)).unwrap();
    lock.lock_shared().unwrap();
    age(&running);
    let job = spill_folder(&w, "1-0123456789abcdef", now, stale_age + secs(1));

    let cleared = temporary::clear_stale(&w.config.data_dir, &mounted, now).unwrap();
    assert!(!crashed.exists());
    assert!(running.exists());
    assert!(!job.exists(), "the data folder's root is swept too");
    assert_eq!(cleared.spill_folders, 2);
    assert_eq!(cleared.spill_folders_in_use, 1);
    // Nothing mounted is nothing to sweep.
    let none = w.config.data_dir.join("not-mounted");
    assert_eq!(
        temporary::clear_stale(&w.config.data_dir, &none, now)
            .unwrap()
            .spill_folders,
        0
    );
}

#[test]
fn a_stale_folder_whose_lock_cannot_be_tried_is_kept_and_counted() {
    // Fail closed: only no lock file, or a lock granted, means not running. A
    // lock file that cannot be opened (a link to itself, which fails whoever
    // runs the test) is kept, and counted as in use.
    let w = world("daily-adhoc-lock-unopenable");
    let now: DateTime<Utc> = NOW.parse().unwrap();
    let stale_age = DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN;
    let session = spill_folder(&w, "adhoc-uNoPeN", now, stale_age + secs(1));
    std::os::unix::fs::symlink(
        crate::adhoc::SESSION_LOCK,
        session.join(crate::adhoc::SESSION_LOCK),
    )
    .unwrap();
    fs::File::open(&session)
        .unwrap()
        .set_modified(std::time::SystemTime::from(
            now - ChronoDuration::from_std(stale_age + secs(1)).unwrap(),
        ))
        .unwrap();

    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(session.exists());
    assert_eq!(report.metadata["spill_folders_removed"], "0");
    assert_eq!(report.metadata["spill_folders_in_use"], "1");
}

#[test]
fn daily_keeps_a_running_jobs_spill_folder() {
    // One touched within the run time limit and margin may be a running job's.
    let (w, [_, _, live]) = spill_folders("daily-spill-live");
    let report = go(&w);
    assert_eq!(code(&report), 0, "{report:?}");
    assert!(live.join("duckdb_temp_storage-1.tmp").exists());
}

// ----------------------------------------- out of memory, and the lake gone

#[test]
fn daily_out_of_memory_before_the_pivot_exits_2() {
    // D29.13, DX, X3: DuckDB runs out of memory in the work before the day's
    // commit (here after the lake is opened, then in the close itself): fatal,
    // fundamental, exit 2, the day not closed and nothing after it done.
    let w = world("daily-oom-before");
    host_file(&w, OLD_SNAPSHOT, b"old");
    let report = crate::lake::starved::under(crate::lake::starved::AFTER_OPENING, || go(&w));
    assert_eq!(code(&report), 2, "{report:#?}");
    assert_eq!(report.reason, "OUT_OF_MEMORY", "{report:#?}");
    assert!(day_rows(&w).is_empty());
    assert!(w.config.data_dir.join(OLD_SNAPSHOT).exists());
    assert!(!export::export_dir(&w.config.data_dir).exists());

    let w = world("daily-oom-close");
    let report = hooked(&w, &|| {
        Err(crate::lake::out_of_memory(
            "Out of Memory Error: failed to pin block",
            "closing the days",
        ))
    });
    assert_eq!(code(&report), 2, "{report:#?}");
    assert_eq!(report.reason, "OUT_OF_MEMORY");
    assert_eq!(count(&w, "SELECT count(*) FROM meta.day_closed"), 0);
    assert!(day_rows(&w).is_empty());
}

#[test]
fn daily_with_the_lake_unavailable_exits_2_without_closing_the_day() {
    // D29.13, DX, X3: a lake that cannot be opened stops the run before the
    // pivot, whatever else is there to do: no day is closed, nothing is
    // exported, pushed or deleted, and no retry follows a 2.
    let mut w = world("daily-no-lake");
    with_bucket(&mut w);
    host_file(&w, OLD_SNAPSHOT, b"old");
    let bucket = Bucket::default();
    let clock = FakeClock::at(NOW);
    let report = run_retrying_with(
        &w,
        &clock,
        &Backend::PlainFile("/nonexistent-dir/lake.duckdb".into()),
        Some(&bucket),
    );
    assert_eq!(code(&report), 2, "{report:#?}");
    assert_eq!(report.reason, "LAKE_UNAVAILABLE");
    assert_eq!(report.metadata["attempts"], "1");
    assert!(clock.slept().is_empty());
    assert!(day_rows(&w).is_empty(), "the world's own lake is untouched");
    assert!(bucket.attempts.borrow().is_empty());
    assert!(!export::export_dir(&w.config.data_dir).exists());
    assert!(w.config.data_dir.join(OLD_SNAPSHOT).exists());
}

/// [`run_retrying`] on a lake and a bucket given.
fn run_retrying_with(
    w: &World,
    clock: &dyn Clock,
    backend: &Backend,
    transport: Option<&dyn Transport>,
) -> Report {
    retrying(clock, &mut || {
        run_with(&w.config, clock, nowhere(), backend, transport)
    })
}

#[test]
fn daily_export_out_of_memory_is_an_error_and_exits_3() {
    // D29.14, DX, X5: the export runs out of memory after the pivot: an error
    // the run carries on past, so the day is closed and the deletions that
    // follow still run, and the exit is 3, not the 2 a failure before the
    // pivot gives.
    let w = world("daily-export-oom");
    host_file(&w, OLD_SNAPSHOT, b"old");
    let report = run_hooked(
        &w.config,
        &FakeClock::at(NOW),
        nowhere(),
        &w.backend(),
        None,
        &|| Ok(()),
        &|lake, file, select| {
            // DuckDB will not take the limit back that far with memory in use
            // (itself the error), and would run out writing the file if it did.
            lake.execute(
                &format!("SET memory_limit='{}';", crate::lake::starved::TINY),
                "taking the memory back",
            )?;
            export::publish(lake, file, select)
        },
    );
    assert_eq!(code(&report), 3, "{report:#?}");
    assert_eq!(report.outcome, Severity::Error);
    assert_eq!(report.errors[0].reason, "OUT_OF_MEMORY", "{report:#?}");
    assert_eq!(report.errors[0].metadata["doing"], "writing an hour");
    assert_eq!(day_rows(&w).len(), 1, "the day is closed");
    assert!(
        !w.config.data_dir.join(OLD_SNAPSHOT).exists(),
        "the deletions after the export ran"
    );
    assert!(report.metadata.contains_key("items_retry_seconds"));
}

// ------------------------------------------------- the order after the close

/// A clock that notes, each time it is read, which of five facts hold: the
/// steps read it at their start and their end, so the notes say when each
/// step's work was first seen done.
struct Noting<'a> {
    inner: FakeClock,
    facts: &'a dyn Fn() -> [bool; 5],
    seen: RefCell<Vec<[bool; 5]>>,
}

impl Clock for Noting<'_> {
    fn now(&self) -> DateTime<Utc> {
        self.seen.borrow_mut().push((self.facts)());
        self.inner.now()
    }

    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }
}

#[test]
fn daily_does_the_export_push_deletions_stale_files_then_items_in_that_order() {
    // DL, D32.9: after the close, the export, the push, the deletions, the
    // stale temporary files, then asking again for the items. Each step's work
    // is first seen done after the earlier step's and before the later one's.
    let mut w = world_with_secret("daily-order");
    with_bucket(&mut w);
    items_that_answered_404(&w);
    let old_export = host_file(&w, "export/item_hour/2026-10-01T00.parquet", b"x");
    let old_snapshot = host_file(&w, OLD_SNAPSHOT, b"old");
    let stale = host_file(
        &w,
        "bronze/commodities/eu/2026-11-20T22.parquet.1-aa.tmp",
        b"x",
    );
    let stub = blizzard(&[
        (7, ResponseTemplate::new(404)),
        (8, ResponseTemplate::new(404)),
    ]);
    let bucket = Bucket::default();
    let data = w.config.data_dir.clone();
    let facts = || {
        let new_item_file = fs::read_dir(data.join("bronze/items"))
            .map(|entries| {
                entries
                    .flatten()
                    .any(|e| e.file_name() != "2026-11-19T103600.parquet")
            })
            .unwrap_or(false);
        [
            data.join("export/item_day.parquet").exists(),
            !bucket.objects().is_empty(),
            !old_export.exists() && !old_snapshot.exists(),
            !stale.exists(),
            new_item_file,
        ]
    };
    let clock = Noting {
        inner: FakeClock::at(NOW),
        facts: &facts,
        seen: RefCell::default(),
    };
    let report = run_with(
        &w.config,
        &clock,
        stub.endpoints(),
        &w.backend(),
        Some(&bucket),
    );
    assert_eq!(code(&report), 0, "{report:#?}");
    let seen = clock.seen.borrow();
    let first: Vec<usize> = (0..5)
        .map(|fact| {
            seen.iter()
                .position(|facts| facts[fact])
                .unwrap_or_else(|| panic!("fact {fact} never held: {seen:?}"))
        })
        .collect();
    assert!(
        first.windows(2).all(|pair| pair[0] < pair[1]),
        "export, push, deletions, stale files, items: first seen at {first:?}"
    );
}

#[test]
fn daily_export_deletions_of_files_and_clearing_run_past_the_deadline() {
    // DL, D32.7, TD-N: the close ends at 01:26, past the 01:25 deadline. The
    // lake's deletions and asking again for the items are left (this world has
    // no bucket, so there is no push to leave), and each is one error, exit 3; the export, the deletion of export hour
    // files, the deletion of host snapshots and the clearing of stale files
    // and spill folders still run.
    let w = world_with_secret("daily-past-deadline");
    items_that_answered_404(&w);
    let old_export = host_file(&w, "export/item_hour/2026-10-01T00.parquet", b"x");
    let old_snapshot = host_file(&w, OLD_SNAPSHOT, b"old");
    let stale = host_file(
        &w,
        "bronze/commodities/eu/2026-11-20T22.parquet.1-aa.tmp",
        b"x",
    );
    let now: DateTime<Utc> = "2026-11-21T00:52:00Z".parse().unwrap();
    let spill = spill_folder(
        &w,
        "1-0123456789abcdef",
        now,
        DAILY_RUN_TIME_LIMIT + TEMPORARY_FILE_MARGIN + secs(1),
    );
    let stub = blizzard(&[(7, ResponseTemplate::new(404))]);
    let old_gold_hour = FOUR_WEEKS_BEFORE_MIDNIGHT - 1;
    old_gold(&w, old_gold_hour);
    let report = go_slow(
        &w,
        &FakeClock::at("2026-11-21T00:52:00Z"),
        stub.endpoints(),
        None,
        secs(34 * 60),
    );
    assert_eq!(code(&report), 3, "{report:#?}");
    assert_eq!(
        reasons(&report),
        ["DAILY_LEFT_FOR_NEXT_RUN", "DAILY_LEFT_FOR_NEXT_RUN"],
        "the lake's deletions and the items, each once"
    );
    assert_eq!(day_rows(&w).len(), 1);
    // What runs past the deadline.
    let export = export::export_dir(&w.config.data_dir);
    assert!(export.join("item_day.parquet").exists());
    assert!(export.join("item_hour/2026-11-20T10.parquet").exists());
    assert!(!old_export.exists());
    assert!(!old_snapshot.exists());
    assert!(!stale.exists());
    assert!(!spill.exists());
    // What it leaves.
    assert!(item_requests(&stub).is_empty());
    assert_eq!(
        count(
            &w,
            &format!(
                "SELECT count(*) FROM gold.item_hour WHERE hour_number(hour) = {}",
                h(old_gold_hour).0
            )
        ),
        1,
        "the lake's old row is left for the next run"
    );
}

#[test]
fn daily_export_stopped_part_way_is_written_again_by_the_next_run() {
    // D32.10, DL: only the daily run time limit bounds the export, and a run
    // stopped there (its process ended, here by a panic) leaves a part-written
    // export. The day is closed, so the next run writes what is lacking and
    // clears the temporary file.
    let w = world("daily-export-stopped");
    let written = std::cell::Cell::new(0_usize);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_hooked(
            &w.config,
            &FakeClock::at(NOW),
            nowhere(),
            &w.backend(),
            None,
            &|| Ok(()),
            &|lake, file, select| {
                written.set(written.get() + 1);
                if written.get() == 5 {
                    fs::write(file.with_extension("parquet.1-aa.tmp"), b"part of a file").unwrap();
                    panic!("the run is stopped at its time limit");
                }
                export::publish(lake, file, select)
            },
        )
    }));
    assert!(stopped.is_err());
    let export = export::export_dir(&w.config.data_dir);
    let hour_files = |table: &str| {
        fs::read_dir(export.join(table))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".parquet"))
            .count()
    };
    assert_eq!(hour_files("item_hour"), 2);
    assert!(!export.join("item_day.parquet").exists());
    assert_eq!(
        day_rows(&w).len(),
        1,
        "the day was closed before the export"
    );

    let report = go_at(&w, "2026-11-21T00:55:00Z", None);
    assert_eq!(code(&report), 0, "{report:#?}");
    assert_eq!(hour_files("item_hour"), 24);
    assert_eq!(hour_files("price_level_hour"), 24);
    assert!(export.join("item_day.parquet").exists());
    let tmp = fs::read_dir(export.join("price_level_hour"))
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
    assert!(!tmp, "the temporary file is cleared");
}

// ------------------------------------------------- the timings, early or left

/// The steps' keys a report carries its times under.
const STEP_KEYS: [&str; 7] = [
    "close_seconds",
    "export_seconds",
    "push_seconds",
    "expiry_seconds",
    "temporary_seconds",
    "adhoc_seconds",
    "items_retry_seconds",
];

/// A daily run as the command makes it: the attempts, and the whole run timed.
fn timed_daily(clock: &dyn Clock, attempt: &mut dyn FnMut() -> Report) -> Report {
    crate::bound::totalled(clock, || retrying(clock, attempt))
}

#[test]
fn daily_after_its_close_reports_all_seven_step_seconds_and_attempts_for_a_step_skipped_or_left() {
    // TM, D35.5: once the close has ended every step has its key, a skipped or
    // left one included, near zero; and `attempts` and `total_seconds`.
    let all_seven = |report: &Report, what: &str| {
        for key in STEP_KEYS {
            assert!(
                report.metadata.contains_key(key),
                "{what}: {key}: {report:#?}"
            );
        }
        assert_eq!(report.metadata["attempts"], "1", "{what}");
        assert!(report.metadata.contains_key("total_seconds"), "{what}");
    };

    // No bucket and no item to ask again: the push and the items are skipped.
    let w = world("daily-six-skipped");
    let clock = FakeClock::at(NOW);
    let report = timed_daily(&clock, &mut || {
        run_with(&w.config, &clock, nowhere(), &w.backend(), None)
    });
    assert_eq!(code(&report), 0, "{report:#?}");
    all_seven(&report, "skipped");
    assert_eq!(report.metadata["push_seconds"], "0.0");
    assert_eq!(report.metadata["items_retry_seconds"], "0.0");

    // The deadline passes in the close: the push, the lake's deletions and the
    // items are left.
    let mut w = world_with_secret("daily-six-left");
    with_bucket(&mut w);
    items_that_answered_404(&w);
    let stub = blizzard(&[(7, ResponseTemplate::new(404))]);
    let bucket = Bucket::default();
    let clock = FakeClock::at("2026-11-21T00:52:00Z");
    let report = timed_daily(&clock, &mut || {
        go_slow(&w, &clock, stub.endpoints(), Some(&bucket), secs(34 * 60))
    });
    assert_eq!(code(&report), 3, "{report:#?}");
    all_seven(&report, "left");
    assert_eq!(report.metadata["close_seconds"], "2040.0");
    assert_eq!(report.metadata["push_seconds"], "0.0");
    assert_eq!(report.metadata["items_retry_seconds"], "0.0");
    assert_eq!(report.metadata["total_seconds"], "2040.0");

    // A step fails.
    let w = world("daily-six-failed");
    let clock = FakeClock::at(NOW);
    let report = timed_daily(&clock, &mut || {
        run_hooked(
            &w.config,
            &clock,
            nowhere(),
            &w.backend(),
            None,
            &|| Ok(()),
            &|_, _, _| Err(io_failure(&io::Error::other("no"), "writing")),
        )
    });
    assert_eq!(code(&report), 3, "{report:#?}");
    all_seven(&report, "failed");
}

#[test]
fn daily_ending_before_its_close_reports_only_the_total_and_attempts() {
    // TM, D35.6: the lock held past the wait, too late to close, the day before
    // not closable and the close failing each end the run before the close has
    // ended: no step has a key, never null or 0; the total and `attempts` stay.
    let only_total_and_attempts = |report: &Report, what: &str| {
        for key in STEP_KEYS {
            assert!(
                !report.metadata.contains_key(key),
                "{what}: {key}: {report:#?}"
            );
        }
        assert_eq!(report.metadata["attempts"], "1", "{what}");
        assert!(report.metadata.contains_key("total_seconds"), "{what}");
    };

    // The lock is held past the wait: ten minutes of the clock.
    let w = world("daily-early-lock");
    let clock = FakeClock::at("2026-11-21T04:00:00Z");
    let _held = lock::acquire(&w.config.lock_file, Duration::ZERO, &clock).unwrap();
    let report = timed_daily(&clock, &mut || {
        run_with(&w.config, &clock, nowhere(), &w.backend(), None)
    });
    assert_eq!(report.reason, "LOCK_WAIT_EXPIRED");
    only_total_and_attempts(&report, "lock held");
    assert_eq!(report.metadata["total_seconds"], "600.0");

    // Too late to close: 03:30's deadline was 03:25.
    let w = world("daily-early-late");
    let clock = FakeClock::at("2026-11-21T03:30:00Z");
    let report = timed_daily(&clock, &mut || {
        run_with(&w.config, &clock, nowhere(), &w.backend(), None)
    });
    assert_eq!(report.reason, "DAILY_TOO_LATE_TO_CLOSE");
    only_total_and_attempts(&report, "too late");

    // The day before cannot yet be closed.
    let w = world("daily-early-not-yet");
    w.open()
        .execute(
            &format!(
                "DELETE FROM meta.processed WHERE hour = {0}; DELETE FROM gold.item_hour WHERE hour = {0};",
                at(23)
            ),
            "taking 23:00 away",
        )
        .unwrap();
    let clock = FakeClock::at("2026-11-21T03:40:00Z");
    let report = timed_daily(&clock, &mut || {
        run_with(&w.config, &clock, nowhere(), &w.backend(), None)
    });
    assert_eq!(report.reason, "DAY_NOT_CLOSABLE");
    only_total_and_attempts(&report, "not closable");

    // The close fails.
    let w = world("daily-early-close-fails");
    let clock = FakeClock::at(NOW);
    let report = timed_daily(&clock, &mut || {
        run_hooked(
            &w.config,
            &clock,
            nowhere(),
            &w.backend(),
            None,
            &|| Err(Failure::unexpected("BOOM", "Unexpected.")),
            &export::publish,
        )
    });
    assert_eq!(code(&report), 70);
    only_total_and_attempts(&report, "close fails");
}
