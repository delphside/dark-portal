//! Closing the days: `gold.item_day`, from `gold.item_hour` and the profile
//! macros (5.2.3 *History*, `docs/5.2.3-consumable-profiles.md`; P9).
//!
//! **A day is closable** once each of its hours is processed or recorded as a
//! gap. The hours before the first snapshot collected are not the day's, so the
//! first day closes on the hours it has. A gap is recorded in the transaction
//! of
//! the hour after it, so a day whose last hour is not yet processed is not
//! closable.
//!
//! **A day is closed** where `meta.day_closed` holds a row of it, written in
//! the transaction that closes it for every day closed, one in which no item
//! had a row included, or where `gold.item_day` already has rows of it (a lake
//! rebuilt with `item_day` restored). The rows of such a day are never
//! recomputed: the close only records it, in the transaction of the others. A
//! closable day not closed is closed, every one in one
//! transaction, which is the run's pivot, by one statement for each day, oldest
//! first, so that a statement's memory is one day's however many there are. The day before today (UTC) must be
//! closable or the run does nothing and ends `75` ([`Closing::NotYet`]): a day
//! that cannot yet be closed is no reason to close an older one, and the next
//! run decides all of them again. A day whose 00:00 is past the hourly keep but
//! whose later hours are not is closed, since expiry runs after the close. A
//! closable day never closed whose every hour is past the hourly keep cannot be
//! closed, since its hours are gone: it is reported in [`Closing::Closed`]'s
//! `expired` once, and recorded in `meta.day_expired` in the same transaction,
//! so the next run does not report it again.

use std::collections::BTreeSet;

use chrono::{DateTime, NaiveDate, Utc};

use crate::collect::failure::Failure;
use crate::collect::snapshot::{quoted, timestamp};
use crate::export::past_keep;
use crate::lake::{HOURS_PER_DAY, Lake, lake_failure};
use crate::transform::MARKET;
use crate::types::Hour;

const CLOSE_SQL: &str = include_str!("../../sql/daily/close.sql");

/// A day, as the days since 1970-01-01.
type Day = i64;

/// What the close found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Closing {
    /// The days now closed, oldest first: none where every closable day was
    /// closed already; and the closable days not closed because every hour of
    /// them is past the hourly keep, oldest first, which were not reported
    /// before.
    Closed {
        days: Vec<NaiveDate>,
        expired: Vec<NaiveDate>,
    },
    /// The day before today cannot yet be closed: this day. Nothing was
    /// changed.
    NotYet(NaiveDate),
}

impl Closing {
    fn nothing() -> Closing {
        Closing::Closed {
            days: Vec::new(),
            expired: Vec::new(),
        }
    }
}

fn hours_per_day() -> i64 {
    i64::from(HOURS_PER_DAY)
}

fn first_hour_of(day: Day) -> i64 {
    day * hours_per_day()
}

fn date_of(day: Day) -> NaiveDate {
    DateTime::from_timestamp(day * 24 * 60 * 60, 0)
        .expect("a day in range")
        .date_naive()
}

/// One number for each row of a query's first column.
fn numbers(lake: &Lake, sql: &str, doing: &str) -> Result<BTreeSet<i64>, Failure> {
    let mut statement = lake
        .connection()
        .prepare(sql)
        .map_err(|e| lake_failure(&e.to_string(), doing))?;
    statement
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(|e| lake_failure(&e.to_string(), doing))?
        .collect::<Result<_, _>>()
        .map_err(|e| lake_failure(&e.to_string(), doing))
}

/// Closes every closable day not yet closed at `now`, in one transaction, one
/// statement a day;
/// `before_commit` runs in it, before the commit, and a failure of it rolls the
/// transaction back. The profile macros must be loaded on the lake.
pub(crate) fn close(
    lake: &Lake,
    now: DateTime<Utc>,
    before_commit: &dyn Fn() -> Result<(), Failure>,
) -> Result<Closing, Failure> {
    let market = quoted(MARKET.as_str());
    let processed = numbers(
        lake,
        &format!("SELECT hour_number(hour) FROM meta.processed WHERE market = {market}"),
        "reading the processed hours",
    )?;
    let Some(&first) = processed.first() else {
        return Ok(Closing::nothing());
    };
    let gaps = numbers(
        lake,
        &format!("SELECT hour_number(hour) FROM meta.gap WHERE market = {market}"),
        "reading the gaps",
    )?;
    let recorded = numbers(
        lake,
        "SELECT CAST(day - DATE '1970-01-01' AS BIGINT) FROM meta.day_closed",
        "reading the closed days",
    )?;
    let held = numbers(
        lake,
        "SELECT DISTINCT CAST(day - DATE '1970-01-01' AS BIGINT) FROM gold.item_day",
        "reading the days with item rows",
    )?;
    // A day with item rows is closed, record or none: never recomputed, only
    // recorded.
    let adopted: Vec<Day> = held.difference(&recorded).copied().collect();
    let closed: BTreeSet<Day> = recorded.union(&held).copied().collect();
    let reported = numbers(
        lake,
        "SELECT CAST(day - DATE '1970-01-01' AS BIGINT) FROM meta.day_expired",
        "reading the days reported as expired",
    )?;

    let today = Hour::containing(now).0.div_euclid(hours_per_day());
    let yesterday = today - 1;
    let accounted = |hour: i64| processed.contains(&hour) || gaps.contains(&hour);
    let closable =
        |day: Day| (first.max(first_hour_of(day))..first_hour_of(day + 1)).all(accounted);

    // A day has hours left unless its last is past the keep too.
    let gone = |day: Day| past_keep(Hour(first_hour_of(day + 1) - 1), now);
    let not_closed: Vec<Day> = (first.div_euclid(hours_per_day())..today)
        .filter(|day| !closed.contains(day))
        .collect();
    let (gone_days, open): (Vec<Day>, Vec<Day>) = not_closed.into_iter().partition(|d| gone(*d));
    if open.contains(&yesterday) && !closable(yesterday) {
        return Ok(Closing::NotYet(date_of(yesterday)));
    }
    let expired: Vec<Day> = gone_days
        .into_iter()
        .filter(|day| closable(*day) && !reported.contains(day))
        .collect();
    let days: Vec<Day> = open.into_iter().filter(|day| closable(*day)).collect();
    if days.is_empty() && expired.is_empty() && adopted.is_empty() {
        return Ok(Closing::nothing());
    }

    let doing = "closing the days";
    if !days.is_empty() {
        lake.execute(
            "CREATE OR REPLACE TEMP TABLE closing_day(day DATE, start_hour TIMESTAMPTZ, \
             first_hour BIGINT, last_hour BIGINT, hours_held UTINYINT);",
            doing,
        )?;
        let rows: Vec<String> = days
            .iter()
            .map(|&day| {
                let from = first.max(first_hour_of(day));
                let to = first_hour_of(day + 1) - 1;
                let held = processed.range(from..=to).count();
                format!(
                    "(DATE '{}', {}, {from}, {to}, {held})",
                    date_of(day),
                    timestamp(Hour(first_hour_of(day)).start().expect("an hour in range"))
                )
            })
            .collect();
        lake.execute(
            &format!("INSERT INTO closing_day VALUES {};", rows.join(", ")),
            doing,
        )?;
    }
    let recorded_at = timestamp(now);
    let result = (|| {
        lake.begin()?;
        if !days.is_empty() {
            // One statement a day, oldest first: its working set is one
            // day's, whatever the backlog (#113).
            for &day in &days {
                lake.execute(
                    &format!("SET VARIABLE closing_date = DATE '{}';", date_of(day)),
                    doing,
                )?;
                lake.execute(CLOSE_SQL, doing)?;
                #[cfg(test)]
                statements::note(lake);
            }
            // Every day closed is recorded, one with no item row too.
            lake.execute(
                &format!("INSERT INTO meta.day_closed SELECT day, {recorded_at} FROM closing_day;"),
                doing,
            )?;
        }
        if !adopted.is_empty() {
            let rows: Vec<String> = adopted
                .iter()
                .map(|&day| format!("(DATE '{}', {recorded_at})", date_of(day)))
                .collect();
            lake.execute(
                &format!("INSERT INTO meta.day_closed VALUES {};", rows.join(", ")),
                doing,
            )?;
        }
        if !expired.is_empty() {
            let rows: Vec<String> = expired
                .iter()
                .map(|&day| format!("(DATE '{}', {recorded_at})", date_of(day)))
                .collect();
            lake.execute(
                &format!("INSERT INTO meta.day_expired VALUES {};", rows.join(", ")),
                doing,
            )?;
        }
        before_commit()?;
        lake.commit()
    })();
    if let Err(failure) = result {
        lake.rollback();
        return Err(failure);
    }
    Ok(Closing::Closed {
        days: days.into_iter().map(date_of).collect(),
        expired: expired.into_iter().map(date_of).collect(),
    })
}

/// A test's view of the close's statements: after each run of `close.sql`, how
/// many days `gold.item_day` holds in the close's transaction. Nothing in the
/// product reads it.
#[cfg(test)]
pub(crate) mod statements {
    use std::cell::RefCell;

    use crate::lake::Lake;

    thread_local! {
        static DAYS: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn note(lake: &Lake) {
        let days: i64 = lake
            .connection()
            .query_row("SELECT count(DISTINCT day) FROM gold.item_day", [], |r| {
                r.get(0)
            })
            .expect("counting the days held");
        DAYS.with(|d| d.borrow_mut().push(days));
    }

    /// The counts noted on this thread since the last call, oldest first.
    pub(crate) fn take() -> Vec<i64> {
        DAYS.with(|d| std::mem::take(&mut *d.borrow_mut()))
    }
}
