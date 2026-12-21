//! The record of the hours `dp collect` refused as too small, which is how a
//! real drop is told from a bad response (5.2.5 *A real drop*,
//! `docs/5.2.5-changes-in-blizzards-responses.md`).
//!
//! It is `state/snapshot-refused.json` under the data folder, outside bronze's
//! snapshot folder, so nothing reads it as a snapshot. Only the run of hours
//! in a row ending at the hour before the one collected is ever read, and a
//! refusal rewrites the file with that run and itself, so what is older, or
//! after a missed hour, goes; an hour kept removes the file. A rerun of an hour
//! the record holds takes the entries before that hour as its run and holds
//! the hour once, as its latest attempt found it; entries after it are dropped,
//! which happens only if the clock went back, and losing a count is the safe
//! side. It is written
//! under a name of the run's own and renamed into place, so two runs never
//! share a temporary file, and it is synced like a bronze file.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::failure::{Failure, io_failure};
use super::snapshot::{rename_into_place, sync_file};
use super::{random_suffix, unique_tag};
use crate::error::ErrorType;
use crate::types::Hour;

const FILE: &str = "state/snapshot-refused.json";

/// An hour refused: an empty snapshot is recorded too, so the run can step
/// over it without counting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Entry {
    pub hour: Hour,
    pub empty: bool,
}

/// Whether `name`, in the record's folder, is a temporary file of a run that
/// was writing the record.
pub(crate) fn is_temporary(name: &str) -> bool {
    name.strip_prefix("snapshot-refused.json.")
        .is_some_and(|rest| rest.ends_with(".tmp"))
}

/// The folder the record is in.
pub(crate) fn folder(data_dir: &Path) -> PathBuf {
    path(data_dir)
        .parent()
        .expect("the record is in a folder")
        .to_path_buf()
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// The hours refused, ascending. A record that is not there holds none; one
/// that is there and cannot be read or parsed is an `Err` with what was wrong,
/// and the run starts again.
pub(crate) fn read(data_dir: &Path) -> Result<Vec<Entry>, String> {
    let text = match std::fs::read_to_string(path(data_dir)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let Value::Array(entries) = serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?
    else {
        return Err("the record is not a list".to_owned());
    };
    let mut refused = Vec::new();
    for entry in &entries {
        let hour = entry.get("hour").and_then(Value::as_i64);
        let empty = entry.get("empty").and_then(Value::as_bool);
        let (Some(hour), Some(empty)) = (hour, empty) else {
            return Err("an entry lacks its hour or its empty mark".to_owned());
        };
        refused.push(Entry {
            hour: Hour(hour),
            empty,
        });
    }
    refused.sort();
    Ok(refused)
}

/// The entries in a row ending at the hour before `hour`, ascending. The
/// record's own entry for `hour`, where a rerun finds one, and any after it
/// are not the run before it.
fn tail(record: &[Entry], hour: Hour) -> Vec<Entry> {
    let mut found = Vec::new();
    let mut expected = hour.0 - 1;
    for entry in record.iter().rev().filter(|e| e.hour < hour) {
        if entry.hour.0 != expected {
            break;
        }
        found.push(*entry);
        expected -= 1;
    }
    found.reverse();
    found
}

/// How many small hours are in a row ending at the hour before `hour`: an
/// empty hour is stepped over, neither counted nor ending the run.
pub(crate) fn small_before(record: &[Entry], hour: Hour) -> usize {
    tail(record, hour).iter().filter(|e| !e.empty).count()
}

/// Records `hour` as refused, `empty` where it had no listings, after the run
/// before it in `record`, which the caller has read.
pub(crate) fn refuse(
    data_dir: &Path,
    hour: Hour,
    empty: bool,
    record: &[Entry],
) -> Result<(), Failure> {
    let mut entries = tail(record, hour);
    entries.push(Entry { hour, empty });
    let body: Vec<Value> = entries
        .iter()
        .map(|e| json!({"hour": e.hour.0, "empty": e.empty}))
        .collect();
    let file = path(data_dir);
    let doing = "writing the record of refused snapshots";
    std::fs::create_dir_all(file.parent().expect("a folder")).map_err(|e| io_failure(&e, doing))?;
    let temporary = file.with_extension(format!(
        "json.{}.tmp",
        unique_tag(std::process::id(), &random_suffix()?)
    ));
    std::fs::write(&temporary, Value::Array(body).to_string())
        .map_err(|e| io_failure(&e, doing))?;
    let placed = sync_file(&temporary, "the record of refused snapshots")
        .and_then(|()| rename_into_place(&temporary, &file, "the record of refused snapshots"));
    match placed {
        Ok(()) => Ok(()),
        Err(Failure::Gone) => Err(Failure::stop(
            ErrorType::TechnicalFundamental,
            "LOCAL_IO_FAILED",
            "The record of refused snapshots was removed while it was written.",
        )),
        Err(other) => {
            let _ = std::fs::remove_file(&temporary);
            Err(other)
        }
    }
}

/// Forgets the run: an hour was kept. A record that cannot be removed is left,
/// since a stale one is harmless.
pub(crate) fn clear(data_dir: &Path) {
    if let Err(e) = std::fs::remove_file(path(data_dir))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, "the record of refused snapshots was not removed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small(h: i64) -> Entry {
        Entry {
            hour: Hour(h),
            empty: false,
        }
    }

    fn empty(h: i64) -> Entry {
        Entry {
            hour: Hour(h),
            empty: true,
        }
    }

    #[test]
    fn the_run_before_an_hour_ends_at_the_hour_before() {
        let record = [small(8), small(10), small(11)];
        assert_eq!(tail(&record, Hour(12)), [small(10), small(11)]);
        assert_eq!(small_before(&record, Hour(12)), 2);
        assert_eq!(small_before(&record, Hour(13)), 0, "12 was missed");
    }

    #[test]
    fn a_rerun_takes_the_entries_before_its_hour_as_its_run() {
        let record = [small(10), small(11)];
        assert_eq!(tail(&record, Hour(11)), [small(10)]);
        assert_eq!(small_before(&record, Hour(11)), 1);
    }

    #[test]
    fn a_rerun_steps_over_an_empty_hour_before_it_and_not_its_own() {
        // empty then small, the small rerun: the empty is stepped over.
        let record = [empty(10), small(11)];
        assert_eq!(tail(&record, Hour(11)), [empty(10)]);
        assert_eq!(small_before(&record, Hour(11)), 0);
        // small then empty, the empty rerun: the small before it counts.
        let record = [small(10), empty(11)];
        assert_eq!(tail(&record, Hour(11)), [small(10)]);
        assert_eq!(small_before(&record, Hour(11)), 1);
    }

    #[test]
    fn an_older_hour_rerun_after_later_entries_drops_them() {
        let record = [small(10), small(11), small(12)];
        assert_eq!(tail(&record, Hour(11)), [small(10)]);
        assert_eq!(tail(&record, Hour(10)), []);
        assert_eq!(small_before(&record, Hour(10)), 0);
    }
}
