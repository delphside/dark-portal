//! The usual refresh time, the warnings that an hour's refresh is far from it
//! or that it is near the hour's start, and the moves of the schedule
//! (5.2.1 *When Blizzard's response changes*, `docs/5.2.1-collection.md`).
//!
//! The usual refresh time is learned from the refresh times bronze already
//! holds, and this module is the one place the rule lives. `dp collect` calls
//! [`warnings`], which reopens the held hours' files to read their
//! `last_modified`; `dp transform` calls [`judge`] for each hour it processes,
//! with the lake's connection, and records what it finds. Times past the hour
//! are on a circle of one hour, so :59 and :01 are two minutes apart.

use std::path::Path;
use std::time::Duration;

use duckdb::Connection;

use crate::error::Report;
use crate::settings::collection::{
    REFRESH_BOUNDARY_MARGIN, REFRESH_TIME_HISTORY, REFRESH_TIME_LEAST_HISTORY,
    REFRESH_TIME_TOLERANCE,
};
use crate::types::Hour;

use chrono::{DateTime, Utc};

use super::clock_text;
use super::snapshot::last_modified_of;

/// The seconds in the hour the times are on a circle of.
const HOUR: u64 = 3600;

/// The refresh time Blizzard usually has, and what it was learned from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Usual {
    /// The median of the held hours' refresh times past the hour.
    pub(crate) past_hour: Duration,
    /// How many held hours it was learned from.
    pub(crate) hours: usize,
}

/// The usual refresh time of `times`, the refresh times past the hour of the
/// last held hours, or `None` where fewer than the *refresh time least
/// history* are given.
///
/// The median on the circle: the circle is cut at its largest gap between two
/// times (the earliest, where several are as large), which makes the times a
/// line, and the median of the line is taken. An even count has two middle
/// times, and the median is the time half way between them, to the second
/// below.
pub(crate) fn usual(times: &[Duration]) -> Option<Usual> {
    if times.len() < REFRESH_TIME_LEAST_HISTORY {
        return None;
    }
    let mut seconds: Vec<u64> = times.iter().map(|t| t.as_secs() % HOUR).collect();
    seconds.sort_unstable();
    let count = seconds.len();
    // The gap after each time, the last time's being across the top of the hour.
    let gap_after = |i: usize| {
        if i + 1 < count {
            seconds[i + 1] - seconds[i]
        } else {
            seconds[0] + HOUR - seconds[i]
        }
    };
    let mut cut = 0;
    for i in 1..count {
        if gap_after(i) > gap_after(cut) {
            cut = i;
        }
    }
    // The line starts after the cut; times that were before it are an hour on.
    let start = (cut + 1) % count;
    let line = |j: usize| {
        let at = (start + j) % count;
        seconds[at] + if at < start { HOUR } else { 0 }
    };
    let middle = if count % 2 == 1 {
        line(count / 2)
    } else {
        (line(count / 2 - 1) + line(count / 2)) / 2
    };
    Some(Usual {
        past_hour: Duration::from_secs(middle % HOUR),
        hours: count,
    })
}

/// How far apart two times past the hour are, the short way round the hour.
pub(crate) fn distance(a: Duration, b: Duration) -> Duration {
    let apart = a.as_secs().abs_diff(b.as_secs()) % HOUR;
    Duration::from_secs(apart.min(HOUR - apart))
}

/// Whether `past` is further than the *refresh time tolerance* from the usual
/// refresh time; exactly the tolerance is not.
pub(crate) fn moved(past: Duration, usual: &Usual) -> bool {
    distance(past, usual.past_hour) > REFRESH_TIME_TOLERANCE
}

/// Whether the usual refresh time is within the *refresh boundary margin* of
/// the hour's start, either side of it, the margin included.
pub(crate) fn near_boundary(usual: &Usual) -> bool {
    distance(usual.past_hour, Duration::ZERO) <= REFRESH_BOUNDARY_MARGIN
}

/// What of the held hours' refresh times could not be read, for the
/// warning `REFRESH_HISTORY_UNREADABLE`: the time is then learned from fewer
/// hours, or none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unread {
    /// The held hours' files that could not be read.
    pub files: usize,
    /// Why nothing could be read at all: bronze's folder, or DuckDB.
    pub detail: Option<String>,
}

impl Unread {
    /// The warning for the hour `hour_label`, where anything was unread.
    pub(crate) fn warning(&self, hour_label: &str) -> Option<Report> {
        if self.files == 0 && self.detail.is_none() {
            return None;
        }
        let report = Report::warning(
            "REFRESH_HISTORY_UNREADABLE",
            "The refresh times of earlier hours could not all be read, so the usual refresh time was learned from fewer hours, or none.",
        )
        .with_metadata("hour", hour_label)
        .with_metadata("files", self.files.to_string());
        Some(match &self.detail {
            Some(detail) => report.with_metadata("detail", detail),
            None => report,
        })
    }
}

/// What the held hours before an hour say of the refresh time.
struct Held {
    /// The last held hours before the hour, the latest first: the *refresh
    /// time history* of them, and `extra` more where [`judge`] looks further
    /// back, each with its refresh time past the hour, or none where its file
    /// cannot be read.
    files: Vec<(Hour, Option<Duration>)>,
    /// What could not be read.
    unread: Unread,
}

impl Held {
    fn read(connection: &Connection, data_dir: &Path, hour: Hour, extra: usize) -> Held {
        let mut unread = Unread::default();
        let held = crate::transform::bronze::hours(data_dir).unwrap_or_else(|failure| {
            unread.detail = Some(match failure {
                crate::collect::failure::Failure::Stop(report) => report.message,
                _ => "bronze's folder could not be read".to_owned(),
            });
            Vec::new()
        });
        let files: Vec<(Hour, Option<Duration>)> = held
            .into_iter()
            .filter(|h| *h < hour)
            .rev()
            .take(REFRESH_TIME_HISTORY + extra)
            .map(|held| (held, refresh_of(connection, data_dir, held)))
            .collect();
        // Only the hours the usual time is learned from are counted, so collect
        // and transform report alike; the extra ones are not.
        unread.files = files
            .iter()
            .take(REFRESH_TIME_HISTORY)
            .filter(|(_, past)| past.is_none())
            .count();
        Held { files, unread }
    }

    /// The usual refresh time of the last *refresh time history* held hours
    /// from the `skip`th latest on (none skipped: before the hour itself). An
    /// hour whose file could not be read is one of them without a time, so it
    /// only lessens the count, and no older hour takes its place.
    fn usual_after(&self, skip: usize) -> Option<Usual> {
        let times: Vec<Duration> = self
            .files
            .iter()
            .skip(skip)
            .take(REFRESH_TIME_HISTORY)
            .filter_map(|(_, past)| *past)
            .collect();
        usual(&times)
    }

    /// Whether the `index`th latest held hour was refreshed further than the
    /// tolerance from the usual time before it.
    fn moved_at(&self, index: usize) -> bool {
        let Some((_, Some(past))) = self.files.get(index) else {
            return false;
        };
        self.usual_after(index + 1)
            .is_some_and(|usual| moved(*past, &usual))
    }
}

/// How long past its hour a `last-modified` is: the one place a refresh time
/// is taken, for the run's report and for the held hours.
pub(crate) fn past_hour(last_modified: DateTime<Utc>) -> Duration {
    let hour = Hour::containing(last_modified);
    (last_modified - hour.start().expect("an hour in range"))
        .to_std()
        .unwrap_or_default()
}

/// The time past its hour of the refresh an hour's bronze file holds; `None`
/// where the file is not there or cannot be read.
fn refresh_of(connection: &Connection, data_dir: &Path, hour: Hour) -> Option<Duration> {
    let file = crate::transform::bronze::path(data_dir, hour);
    last_modified_of(connection, &file).ok()?.map(past_hour)
}

/// What `dp collect` finds of the refresh time for the hour just collected.
pub(crate) struct Found {
    /// `REFRESH_TIME_MOVED`, `REFRESH_NEAR_HOUR_BOUNDARY` and
    /// `REFRESH_HISTORY_UNREADABLE`, where they apply.
    pub(crate) warnings: Vec<Report>,
}

/// The warnings of the hour `hour_label`, refreshed at `past` past it, which
/// has just been collected: `REFRESH_TIME_MOVED` where it is further than the
/// tolerance from the usual refresh time of the hours held before `hour`, and
/// `REFRESH_NEAR_HOUR_BOUNDARY` where that usual time is near the hour's start.
/// None of those where there are too few held hours to learn it from.
pub(crate) fn warnings(data_dir: &Path, hour: Hour, hour_label: &str, past: Duration) -> Found {
    warnings_with(Connection::open_in_memory, data_dir, hour, hour_label, past)
}

/// [`warnings`], DuckDB opened by `open`.
pub(super) fn warnings_with(
    open: impl FnOnce() -> duckdb::Result<Connection>,
    data_dir: &Path,
    hour: Hour,
    hour_label: &str,
    past: Duration,
) -> Found {
    let connection = match open() {
        Ok(connection) => connection,
        Err(e) => {
            let unread = Unread {
                files: 0,
                detail: Some(format!("DuckDB could not be opened: {e}")),
            };
            return Found {
                warnings: unread.warning(hour_label).into_iter().collect(),
            };
        }
    };
    let held = Held::read(&connection, data_dir, hour, 0);
    let mut reports = Vec::new();
    if let Some(usual) = held.usual_after(0) {
        if moved(past, &usual) {
            reports.push(time_moved(hour_label, past, &usual));
        }
        if near_boundary(&usual) {
            reports.push(near_hour_boundary(hour_label, &usual));
        }
    }
    reports.extend(held.unread.warning(hour_label));
    Found { warnings: reports }
}

/// What a move of the schedule did at an hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// A run of hours refreshed further than the tolerance from the usual time
    /// began.
    Moved,
    /// A run that was recorded as moved ended.
    Ended,
}

impl ChangeKind {
    /// The `kind` of `reference.refresh_move`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Moved => "moved",
            ChangeKind::Ended => "ended",
        }
    }
}

/// A row of `reference.refresh_move`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) kind: ChangeKind,
    /// `Moved`: the first hour of the run. `Ended`: the first hour back within
    /// the tolerance.
    pub(crate) hour: Hour,
    /// That hour's refresh time past the hour.
    pub(crate) past_hour: Duration,
    /// `Moved`: the usual time it moved from. `Ended`: the usual time now.
    pub(crate) usual: Usual,
}

/// What judging an hour found.
pub(crate) struct Judged {
    /// The row to record, where the hour confirms a move or ends one.
    pub(crate) change: Option<Change>,
    /// What of the history could not be read.
    pub(crate) unread: Unread,
}

/// The change `hour`, the hour being processed, makes to the record of
/// moves, judged from bronze alone, so a rebuild of the lake finds the same.
///
/// A move is a run of two or more hours in a row, each further than the
/// tolerance from the usual time before it, so one odd hour only warns. It is
/// recorded as `Moved`, at its first hour, when its second is processed. It
/// ends at the first hour back within the tolerance of the usual time, either
/// because the schedule returned or because the usual time has followed it, and
/// that hour is recorded as `Ended`, once. A run of one hour has no row.
pub(crate) fn judge(connection: &Connection, data_dir: &Path, hour: Hour) -> Judged {
    let held = Held::read(connection, data_dir, hour, 2);
    let change = refresh_of(connection, data_dir, hour).and_then(|own| {
        let usual = held.usual_after(0)?;
        if moved(own, &usual) {
            if !held.moved_at(0) || held.moved_at(1) {
                return None;
            }
            let (first, Some(past_hour)) = *held.files.first()? else {
                return None;
            };
            return Some(Change {
                kind: ChangeKind::Moved,
                hour: first,
                past_hour,
                usual: held.usual_after(1)?,
            });
        }
        (held.moved_at(0) && held.moved_at(1)).then_some(Change {
            kind: ChangeKind::Ended,
            hour,
            past_hour: own,
            usual,
        })
    });
    Judged {
        change,
        unread: held.unread,
    }
}

fn time_moved(hour_label: &str, past: Duration, usual: &Usual) -> Report {
    Report::warning(
        "REFRESH_TIME_MOVED",
        &format!(
            "Blizzard refreshed the snapshot more than {} minutes from the time it usually does.",
            REFRESH_TIME_TOLERANCE.as_secs() / 60
        ),
    )
    .with_metadata("hour", hour_label)
    .with_metadata("refresh_past_hour", clock_text(past))
    .with_metadata("usual_refresh_past_hour", clock_text(usual.past_hour))
    .with_metadata("hours_learned_from", usual.hours.to_string())
    .with_metadata("tolerance", clock_text(REFRESH_TIME_TOLERANCE))
}

fn near_hour_boundary(hour_label: &str, usual: &Usual) -> Report {
    Report::warning(
        "REFRESH_NEAR_HOUR_BOUNDARY",
        "Blizzard usually refreshes the snapshot so near the start of the hour that its refreshes may date two snapshots to one hour, or none to another.",
    )
    .with_metadata("hour", hour_label)
    .with_metadata("usual_refresh_past_hour", clock_text(usual.past_hour))
    .with_metadata("hours_learned_from", usual.hours.to_string())
    .with_metadata("margin", clock_text(REFRESH_BOUNDARY_MARGIN))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(mm: u64, ss: u64) -> Duration {
        Duration::from_secs(mm * 60 + ss)
    }

    fn usual_of(times: &[Duration]) -> Duration {
        usual(times).expect("enough hours").past_hour
    }

    #[test]
    fn fewer_than_the_least_history_learn_nothing_and_the_least_does() {
        let few = vec![secs(46, 0); REFRESH_TIME_LEAST_HISTORY - 1];
        assert_eq!(usual(&few), None);
        let enough = vec![secs(46, 0); REFRESH_TIME_LEAST_HISTORY];
        let learned = usual(&enough).unwrap();
        assert_eq!(learned.past_hour, secs(46, 0));
        assert_eq!(learned.hours, REFRESH_TIME_LEAST_HISTORY);
    }

    #[test]
    fn the_usual_time_is_the_median_of_an_odd_count() {
        let times = [
            secs(46, 2),
            secs(45, 57),
            secs(46, 0),
            secs(31, 40),
            secs(46, 1),
            secs(46, 0),
            secs(50, 0),
        ];
        assert_eq!(usual_of(&times), secs(46, 0));
    }

    #[test]
    fn an_even_count_has_the_time_half_way_between_its_two_middle_times() {
        let times = [
            secs(45, 0),
            secs(45, 0),
            secs(45, 0),
            secs(46, 0),
            secs(46, 0),
            secs(46, 1),
        ];
        // The middle two are 45:00 and 46:00.
        let mut times = times.to_vec();
        times[3] = secs(46, 0);
        assert_eq!(usual_of(&times), secs(45, 30));
        // Half way to the second below.
        let odd_seconds = [
            secs(45, 0),
            secs(45, 0),
            secs(45, 0),
            secs(45, 1),
            secs(46, 0),
            secs(46, 0),
        ];
        assert_eq!(usual_of(&odd_seconds), secs(45, 0));
    }

    #[test]
    fn the_order_the_times_come_in_does_not_matter() {
        let mut times = vec![
            secs(46, 2),
            secs(45, 57),
            secs(46, 0),
            secs(46, 1),
            secs(46, 0),
            secs(47, 0),
        ];
        let first = usual(&times);
        times.reverse();
        assert_eq!(usual(&times), first);
    }

    #[test]
    fn minutes_wrap_round_the_hour() {
        // :59 and :01 are two minutes apart.
        assert_eq!(distance(secs(59, 0), secs(1, 0)), secs(2, 0));
        assert_eq!(distance(secs(1, 0), secs(59, 0)), secs(2, 0));
        assert_eq!(distance(secs(0, 0), secs(30, 0)), secs(30, 0));
        assert_eq!(distance(secs(46, 0), secs(46, 0)), secs(0, 0));
        // The median wraps too: times either side of the hour.
        let across = [
            secs(59, 0),
            secs(59, 30),
            secs(0, 30),
            secs(1, 0),
            secs(59, 40),
            secs(0, 10),
            secs(0, 20),
        ];
        assert_eq!(usual_of(&across), secs(0, 10));
        let even = [
            secs(58, 0),
            secs(58, 0),
            secs(59, 0),
            secs(1, 0),
            secs(2, 0),
            secs(2, 0),
        ];
        assert_eq!(usual_of(&even), secs(0, 0));
    }

    #[test]
    fn a_usual_time_within_the_margin_of_the_hour_is_near_its_boundary() {
        let at = |past| Usual {
            past_hour: past,
            hours: 24,
        };
        assert!(near_boundary(&at(secs(0, 0))));
        assert!(near_boundary(&at(secs(5, 0))));
        assert!(near_boundary(&at(secs(55, 0))));
        assert!(!near_boundary(&at(secs(5, 1))));
        assert!(!near_boundary(&at(secs(54, 59))));
        assert!(!near_boundary(&at(secs(46, 0))));
    }

    #[test]
    fn exactly_the_tolerance_is_as_expected_and_a_second_over_moved() {
        let learned = Usual {
            past_hour: secs(46, 0),
            hours: 24,
        };
        assert!(!moved(secs(56, 0), &learned));
        assert!(!moved(secs(36, 0), &learned));
        assert!(moved(secs(56, 1), &learned));
        assert!(moved(secs(35, 59), &learned));
        // And across the top of the hour.
        let late = Usual {
            past_hour: secs(55, 0),
            hours: 24,
        };
        assert!(!moved(secs(5, 0), &late));
        assert!(moved(secs(5, 1), &late));
    }

    #[test]
    fn a_lasting_move_warns_until_the_median_follows_it() {
        let mut history: Vec<Duration> = vec![secs(46, 0); REFRESH_TIME_HISTORY];
        let new = secs(31, 40);
        let mut warned = 0;
        // Each new hour is judged against the hours before it, then held.
        for _ in 0..REFRESH_TIME_HISTORY {
            let learned = usual(&history[history.len() - REFRESH_TIME_HISTORY..]).unwrap();
            if moved(new, &learned) {
                warned += 1;
            } else {
                break;
            }
            history.push(new);
        }
        // Warned until the new time is half the history, then no more.
        assert_eq!(warned, REFRESH_TIME_HISTORY / 2);
        let learned = usual(&history[history.len() - REFRESH_TIME_HISTORY..]).unwrap();
        assert_eq!(learned.past_hour, secs(38, 50));
        assert!(!moved(new, &learned));
    }
}
