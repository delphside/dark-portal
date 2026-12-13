//! The usual refresh time and the warning that an hour's refresh is far from
//! it (5.2.1 *When Blizzard's response changes*,
//! `docs/5.2.1-collection.md`).
//!
//! The usual refresh time is learned from the refresh times bronze already
//! holds, the one place the rule lives: `dp collect` raises the warning, and
//! reads the held hours' `last_modified` where it reads the earlier hours'
//! sizes. Times past the hour are on a circle of one hour, so :59 and :01 are
//! two minutes apart.

use std::path::Path;
use std::time::Duration;

use duckdb::Connection;

use crate::error::Report;
use crate::settings::collection::{
    REFRESH_BOUNDARY_MARGIN, REFRESH_TIME_HISTORY, REFRESH_TIME_LEAST_HISTORY,
    REFRESH_TIME_TOLERANCE,
};
use crate::types::Hour;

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

/// What the held hours before an hour say of the refresh time.
struct Held {
    /// The held hours before the hour, the latest first, as many as the
    /// *refresh time history* and two more ([`move_at`] looks two hours back),
    /// each with its refresh time past the hour. A file that cannot be read
    /// gives none, so the time is learned from fewer hours.
    hours: Vec<(Hour, Duration)>,
    /// How many of those files could not be read.
    unreadable: usize,
}

impl Held {
    fn read(connection: &Connection, data_dir: &Path, hour: Hour) -> Held {
        let held = crate::transform::bronze::hours(data_dir).unwrap_or_default();
        let mut hours = Vec::new();
        let mut unreadable = 0;
        for held in held
            .into_iter()
            .filter(|h| *h < hour)
            .rev()
            .take(REFRESH_TIME_HISTORY + 2)
        {
            match refresh_of(connection, data_dir, held) {
                Some(past) => hours.push((held, past)),
                None => unreadable += 1,
            }
        }
        Held { hours, unreadable }
    }

    /// The usual refresh time of the hours held before the `skip`th latest of
    /// them (none skipped: before the hour itself), from at most the *refresh
    /// time history* of them.
    fn usual_after(&self, skip: usize) -> Option<Usual> {
        let times: Vec<Duration> = self
            .hours
            .iter()
            .skip(skip)
            .map(|(_, past)| *past)
            .collect();
        usual(&times[..times.len().min(REFRESH_TIME_HISTORY)])
    }

    /// Whether the `index`th latest held hour was refreshed further than the
    /// tolerance from the usual time before it.
    fn moved_at(&self, index: usize) -> bool {
        let Some((_, past)) = self.hours.get(index) else {
            return false;
        };
        self.usual_after(index + 1)
            .is_some_and(|usual| moved(*past, &usual))
    }
}

/// The time past its hour of the refresh an hour's bronze file holds; `None`
/// where the file is not there or cannot be read.
pub(crate) fn refresh_of(connection: &Connection, data_dir: &Path, hour: Hour) -> Option<Duration> {
    let file = crate::transform::bronze::path(data_dir, hour);
    let modified = last_modified_of(connection, &file).ok()??;
    (modified - hour.start()?).to_std().ok()
}

/// What `dp collect` finds of the refresh time for the hour just collected.
pub(crate) struct Found {
    /// `REFRESH_TIME_MOVED` and `REFRESH_NEAR_HOUR_BOUNDARY`, where they apply.
    pub(crate) warnings: Vec<Report>,
    /// The held hours' files that could not be read.
    pub(crate) unreadable: usize,
}

/// The warnings of the hour `hour_label`, refreshed at `past` past it, which
/// has just been collected: `REFRESH_TIME_MOVED` where it is further than the
/// tolerance from the usual refresh time of the hours held before `hour`, and
/// `REFRESH_NEAR_HOUR_BOUNDARY` where that usual time is near the hour's start.
/// None where there are too few held hours to learn it from.
pub(crate) fn warnings(data_dir: &Path, hour: Hour, hour_label: &str, past: Duration) -> Found {
    let Ok(connection) = Connection::open_in_memory() else {
        return Found {
            warnings: Vec::new(),
            unreadable: 0,
        };
    };
    let held = Held::read(&connection, data_dir, hour);
    let mut reports = Vec::new();
    if let Some(usual) = held.usual_after(0) {
        if moved(past, &usual) {
            reports.push(time_moved(hour_label, past, &usual));
        }
        if near_boundary(&usual) {
            reports.push(near_hour_boundary(hour_label, &usual));
        }
    }
    Found {
        warnings: reports,
        unreadable: held.unreadable,
    }
}

/// A move of the schedule: the first hour of a run of hours refreshed further
/// than the tolerance from the usual time, which is the usual time before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Move {
    /// The first hour of the run.
    pub(crate) hour: Hour,
    /// The hour's refresh time past the hour.
    pub(crate) past_hour: Duration,
    /// The usual time it moved from.
    pub(crate) usual: Usual,
}

/// The move that `hour`, the hour being processed, confirms: it and the held
/// hour before it are both refreshed further than the tolerance from the usual
/// time before each, and the held hour before those was not. A move is the
/// first of such a run of two or more hours, so one odd hour only warns; a run
/// ends at the first hour back within the tolerance, by which the usual time
/// has followed, and a longer run is recorded once. Judged from bronze alone,
/// so a rebuild of the lake finds the same moves.
pub(crate) fn move_at(connection: &Connection, data_dir: &Path, hour: Hour) -> Option<Move> {
    let own = refresh_of(connection, data_dir, hour)?;
    let held = Held::read(connection, data_dir, hour);
    if !moved(own, &held.usual_after(0)?) || !held.moved_at(0) || held.moved_at(1) {
        return None;
    }
    let (first, past_hour) = *held.hours.first()?;
    Some(Move {
        hour: first,
        past_hour,
        usual: held.usual_after(1)?,
    })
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
