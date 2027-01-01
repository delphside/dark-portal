//! What `dp daily` deletes once it is past its keep (K1, K2, K3;
//! 5.4.2 *Expiry*, `docs/5.4.2-storage-schema.md`).
//!
//! A keep deletes what is older than it, by the hour or day the row or file is
//! for, and what is exactly the keep old stays ([`crate::export::past`]).
//! Every step is repeatable: the next run deletes what this one did not.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, NaiveTime, SecondsFormat, Utc};
use duckdb::Connection;

use crate::collect::bronze_dir;
use crate::collect::failure::{Failure, io_failure};
use crate::collect::snapshot::timestamp;
use crate::export::{expired_hour_files, past};
use crate::lake::{Backend, Lake, lake_failure};
use crate::settings::storage::{DAILY_KEEP, HOURLY_KEEP, LAKE_SNAPSHOT_KEEP, SILVER_KEEP};
use crate::transform::bronze::{hour_of, relative};

/// The keeps the lake's tables are deleted by.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Keeps {
    pub hourly: Option<Duration>,
    pub daily: Option<Duration>,
    pub silver: Option<Duration>,
}

impl Keeps {
    /// The settings' own.
    pub(crate) const SETTINGS: Keeps = Keeps {
        hourly: HOURLY_KEEP,
        daily: DAILY_KEEP,
        silver: SILVER_KEEP,
    };
}

/// The lake's tables with a keep, each with the column that says which hour or
/// day a row is for. `meta`, and the live listings and their history (kept
/// while live), have none.
fn kept_tables(keeps: &Keeps) -> [(&'static str, &'static str, bool, Option<Duration>); 5] {
    [
        ("gold.price_level_hour", "hour", false, keeps.hourly),
        ("gold.item_hour", "hour", false, keeps.hourly),
        ("gold.item_day", "day", true, keeps.daily),
        ("silver.event", "hour", false, keeps.silver),
        ("silver.listing_record", "ended", false, keeps.silver),
    ]
}

/// The SQL condition that a row is past `keep` at `now`: its hour starts before
/// `now` less the keep, or its day does.
fn past_condition(column: &str, is_day: bool, keep: Duration, now: DateTime<Utc>) -> String {
    let oldest_kept = now - ChronoDuration::from_std(keep).unwrap_or(ChronoDuration::MAX);
    if is_day {
        // A day starts at its midnight: it is past the keep where that is
        // before the moment, so the first day not past is the one starting at
        // or after it.
        let first_kept = if oldest_kept.time() == NaiveTime::MIN {
            oldest_kept.date_naive()
        } else {
            oldest_kept.date_naive() + ChronoDuration::days(1)
        };
        format!("{column} < DATE '{first_kept}'")
    } else {
        format!("{column} < {}", timestamp(oldest_kept))
    }
}

/// Deletes the lake's rows past their keeps, in one transaction; how many.
pub(crate) fn delete_rows(
    lake: &Lake,
    now: DateTime<Utc>,
    keeps: &Keeps,
) -> Result<usize, Failure> {
    let doing = "deleting the rows past their keep";
    lake.begin()?;
    let mut deleted = 0;
    let result = (|| {
        for (table, column, is_day, keep) in kept_tables(keeps) {
            let Some(keep) = keep else { continue };
            deleted += lake
                .connection()
                .execute(
                    &format!(
                        "DELETE FROM {table} WHERE {}",
                        past_condition(column, is_day, keep, now)
                    ),
                    [],
                )
                .map_err(|e| lake_failure(&e.to_string(), doing))?;
        }
        lake.commit()
    })();
    match result {
        Ok(()) => Ok(deleted),
        Err(failure) => {
            lake.rollback();
            Err(failure)
        }
    }
}

/// The IDs of the snapshots in `snapshots` (a relation with `snapshot_id` and
/// a `TIMESTAMPTZ` `snapshot_time`) that are older than `oldest_kept`, oldest
/// first, and never the latest. DuckDB compares them, as timestamps.
/// DuckLake's own `older_than` has a SQLite catalog compare the times as text,
/// which takes every snapshot on the bound's date.
fn expired_snapshots(
    connection: &Connection,
    snapshots: &str,
    oldest_kept: DateTime<Utc>,
) -> duckdb::Result<Vec<i64>> {
    let sql = format!(
        "WITH snapshots AS (SELECT snapshot_id, snapshot_time FROM {snapshots}) \
         SELECT snapshot_id FROM snapshots WHERE snapshot_time < {} \
         AND snapshot_id < (SELECT max(snapshot_id) FROM snapshots) \
         ORDER BY snapshot_id",
        timestamp(oldest_kept)
    );
    connection
        .prepare(&sql)?
        .query_map([], |row| row.get(0))?
        .collect()
}

/// The call that expires the snapshots `ids`; none where there are none.
fn expire_call(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "CALL ducklake_expire_snapshots('{}', versions => [{}]);",
        crate::lake::CATALOG,
        joined(ids, ", ")
    ))
}

fn joined(ids: &[i64], separator: &str) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(separator)
}

/// Makes the lake's files follow its rows: under DuckLake, expires the
/// snapshots older than the lake snapshot keep before `now`, then cleans up the
/// files that no snapshot holds any more. A snapshot within the keep stays, with
/// the rows it holds that were since deleted, so a past state of the lake is
/// queryable for the keep. A plain file, which tests use, has no such files. It
/// runs every time, so a clean-up that failed is done by the next run whether or
/// not it deleted a row.
///
/// Puts in `metadata` the bound it expires by (`snapshot_expiry_bound`) and,
/// once they are expired, the snapshots' IDs (`snapshots_expired`).
pub(crate) fn clean_up_files(
    lake: &Lake,
    backend: &Backend,
    now: DateTime<Utc>,
    metadata: &mut BTreeMap<String, String>,
) -> Result<(), Failure> {
    match backend {
        Backend::DuckLake { .. } => {}
        Backend::PlainFile(_) => return Ok(()),
    }
    let doing = "expiring snapshots and cleaning up the lake's files";
    let oldest_kept =
        now - ChronoDuration::from_std(LAKE_SNAPSHOT_KEEP).unwrap_or(ChronoDuration::MAX);
    metadata.insert(
        "snapshot_expiry_bound".to_owned(),
        oldest_kept.to_rfc3339_opts(SecondsFormat::Micros, false),
    );
    let catalog = crate::lake::CATALOG;
    let ids = expired_snapshots(
        lake.connection(),
        &format!("ducklake_snapshots('{catalog}')"),
        oldest_kept,
    )
    .map_err(|e| lake_failure(&e.to_string(), doing))?;
    if let Some(call) = expire_call(&ids) {
        lake.execute(&call, doing)?;
    }
    metadata.insert("snapshots_expired".to_owned(), joined(&ids, ","));
    lake.execute(
        &format!("CALL ducklake_cleanup_old_files('{catalog}', cleanup_all => true);"),
        doing,
    )
}

/// What a deletion of files did.
#[derive(Debug, Default)]
pub(crate) struct Deleted {
    /// How many files were deleted.
    pub files: usize,
    /// Each failure carried on past.
    pub failures: Vec<(String, Failure)>,
}

fn remove(path: &Path, name: String, into: &mut Deleted) {
    match std::fs::remove_file(path) {
        Ok(()) => into.files += 1,
        // Gone already is as deleted.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => into
            .failures
            .push((name, io_failure(&e, "deleting a file past its keep"))),
    }
}

/// Deletes the export's hour files past the hourly keep.
pub(crate) fn delete_export_hours(data_dir: &Path, now: DateTime<Utc>) -> Result<Deleted, Failure> {
    let mut deleted = Deleted::default();
    for file in expired_hour_files(data_dir, now)? {
        let name = file.to_string_lossy().into_owned();
        remove(&file, name, &mut deleted);
    }
    Ok(deleted)
}

/// Deletes the host's bronze snapshot files past the keep on the host: where the
/// environment has a bucket, only those `held_by_bucket` says it holds (`None`
/// where it has no bucket, and every one past the keep goes). Item files are
/// kept. The files past the keep that were not deleted for want of the bucket
/// are counted.
pub(crate) fn delete_host_snapshots(
    data_dir: &Path,
    now: DateTime<Utc>,
    keep: Option<Duration>,
    held_by_bucket: Option<&std::collections::BTreeSet<String>>,
) -> Result<(Deleted, usize), Failure> {
    let mut deleted = Deleted::default();
    let mut waiting = 0;
    let entries = match std::fs::read_dir(bronze_dir(data_dir)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((deleted, 0)),
        Err(e) => return Err(io_failure(&e, "reading bronze's snapshot folder")),
    };
    let mut files: Vec<_> = entries.flatten().collect();
    files.sort_by_key(|entry| entry.file_name());
    for entry in files {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(hour) = hour_of(&name) else { continue };
        if !past(keep, hour, now) {
            continue;
        }
        if held_by_bucket.is_some_and(|held| !held.contains(&relative(data_dir, hour))) {
            waiting += 1;
            continue;
        }
        remove(&entry.path(), name, &mut deleted);
    }
    Ok((deleted, waiting))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(time).unwrap().to_utc()
    }

    /// The snapshots of `list` that a run at `now` with the lake snapshot keep
    /// expires, chosen by DuckDB as from `ducklake_snapshots()`.
    fn expired(list: &[(i64, &str)], now: &str) -> Vec<i64> {
        let rows = list
            .iter()
            .map(|(id, time)| format!("({id}, {})", timestamp(at(time))))
            .collect::<Vec<_>>()
            .join(", ");
        let keep = ChronoDuration::from_std(LAKE_SNAPSHOT_KEEP).unwrap();
        expired_snapshots(
            &Connection::open_in_memory().unwrap(),
            &format!("(VALUES {rows}) AS listed(snapshot_id, snapshot_time)"),
            at(now) - keep,
        )
        .unwrap()
    }

    // The keep is 7 days: at this run the bound is 2026-12-19 12:00.
    const NOW: &str = "2026-12-26T12:00:00Z";

    #[test]
    fn daily_expires_lake_snapshots_older_than_7_days() {
        let list = [
            (1, "2026-12-18T23:35:00Z"),
            // On the bound's date, earlier and later in the day than its time.
            (2, "2026-12-19T00:35:00Z"),
            (3, "2026-12-19T11:59:59.999999Z"),
            (4, "2026-12-19T12:00:00Z"),
            (5, "2026-12-19T12:00:00.25Z"),
            (6, "2026-12-19T23:35:00Z"),
            (7, "2026-12-26T11:00:00Z"),
        ];
        assert_eq!(expired(&list, NOW), [1, 2, 3]);
    }

    #[test]
    fn the_latest_snapshot_is_never_expired() {
        let list = [(1, "2026-11-01T00:00:00Z"), (2, "2026-11-02T00:00:00Z")];
        assert_eq!(expired(&list, NOW), [1]);
        assert_eq!(expired(&list[1..], NOW), [0i64; 0]);
    }

    #[test]
    fn nothing_old_enough_makes_no_expire_call() {
        let list = [(1, "2026-12-19T12:00:00Z"), (2, "2026-12-26T11:00:00Z")];
        let ids = expired(&list, NOW);
        assert_eq!(ids, [0i64; 0]);
        assert_eq!(expire_call(&ids), None);
    }

    #[test]
    fn the_snapshots_are_expired_by_their_ids() {
        assert_eq!(
            expire_call(&[193, 194]).unwrap(),
            format!(
                "CALL ducklake_expire_snapshots('{}', versions => [193, 194]);",
                crate::lake::CATALOG
            )
        );
    }

    /// A DuckLake over a SQLite catalog, as production's.
    struct DuckLake {
        dir: std::path::PathBuf,
        backend: Backend,
    }

    impl DuckLake {
        fn new(name: &str) -> DuckLake {
            let dir = std::env::temp_dir().join(format!("dp-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let backend = Backend::DuckLake {
                data_dir: dir.clone(),
            };
            DuckLake { dir, backend }
        }

        fn open(&self) -> Lake {
            Lake::open(&self.backend, &self.dir.join("tmp")).unwrap()
        }

        /// Sets each snapshot's time in the catalog, in the text DuckLake
        /// itself writes there.
        fn set_times(&self, times: &[&str]) {
            let connection = Connection::open_in_memory().unwrap();
            connection
                .execute_batch(&format!(
                    "LOAD sqlite; ATTACH '{}' AS catalog (TYPE sqlite);",
                    self.backend.catalog_path().display()
                ))
                .unwrap();
            for (id, time) in times.iter().enumerate() {
                let set = connection
                    .execute(
                        &format!(
                            "UPDATE catalog.ducklake_snapshot SET snapshot_time = '{time}+00' \
                             WHERE snapshot_id = {id}"
                        ),
                        [],
                    )
                    .unwrap();
                assert_eq!(set, 1, "snapshot {id}");
            }
        }

        /// How many Parquet files the lake's folder holds.
        fn parquet_files(&self) -> usize {
            fn under(dir: &Path) -> usize {
                std::fs::read_dir(dir)
                    .unwrap()
                    .flatten()
                    .map(|entry| entry.path())
                    .map(|path| {
                        if path.is_dir() {
                            under(&path)
                        } else {
                            usize::from(path.extension().is_some_and(|e| e == "parquet"))
                        }
                    })
                    .sum()
            }
            under(&self.dir.join("lake").join("data"))
        }
    }

    fn snapshot_ids(lake: &Lake) -> Vec<i64> {
        lake.connection()
            .prepare(&format!(
                "SELECT snapshot_id FROM ducklake_snapshots('{}') ORDER BY 1",
                crate::lake::CATALOG
            ))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<duckdb::Result<_>>()
            .unwrap()
    }

    // CI installs no DuckDB extensions: run by hand where they are installed
    // (`cargo run --example install_extensions`), with
    // `cargo test --lib expiry -- --ignored`.
    #[test]
    #[ignore = "needs the DuckLake and SQLite extensions, run by hand"]
    fn a_ducklake_on_sqlite_expires_only_the_snapshots_older_than_the_keep() {
        let ducklake = DuckLake::new("ducklake-expiry");
        {
            let lake = ducklake.open();
            // One statement, one snapshot, after the catalog's own snapshot 0.
            // Snapshot 2's file is held by it alone, snapshot 4's likewise.
            for sql in [
                "CREATE TABLE main.t (x INTEGER)",
                "INSERT INTO main.t VALUES (1)",
                "DELETE FROM main.t WHERE x = 1",
                "INSERT INTO main.t VALUES (2)",
                "DELETE FROM main.t WHERE x = 2",
                "INSERT INTO main.t VALUES (3)",
            ] {
                lake.execute(sql, "making snapshots").unwrap();
            }
        }
        // At `NOW` the bound is 2026-12-19 12:00.
        ducklake.set_times(&[
            "2026-12-18 23:35:00",
            "2026-12-19 00:35:10.136382",
            "2026-12-19 11:35:10",
            "2026-12-19 11:59:59.9908",
            "2026-12-19 12:30:00.25",
            "2026-12-19 23:35:17",
            "2026-12-26 00:50:00",
        ]);
        assert_eq!(ducklake.parquet_files(), 3);
        let lake = ducklake.open();

        let mut metadata = BTreeMap::new();
        clean_up_files(&lake, &ducklake.backend, at(NOW), &mut metadata).unwrap();
        assert_eq!(snapshot_ids(&lake), [4, 5, 6]);
        assert_eq!(metadata["snapshots_expired"], "0,1,2,3");
        assert_eq!(
            metadata["snapshot_expiry_bound"],
            "2026-12-19T12:00:00.000000+00:00"
        );
        // Only the file the expired snapshots alone held is gone: the one a
        // kept snapshot holds stays, and is still read.
        assert_eq!(ducklake.parquet_files(), 2);
        let held: i64 = lake
            .connection()
            .query_row("SELECT x FROM main.t AT (VERSION => 4)", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(held, 2);

        // Every snapshot is old: the latest stays, with its file.
        let later = at("2027-02-01T00:00:00Z");
        clean_up_files(&lake, &ducklake.backend, later, &mut metadata).unwrap();
        assert_eq!(snapshot_ids(&lake), [6]);
        assert_eq!(metadata["snapshots_expired"], "4,5");
        assert_eq!(ducklake.parquet_files(), 1);

        // Nothing left to expire: the run still cleans up.
        clean_up_files(&lake, &ducklake.backend, later, &mut metadata).unwrap();
        assert_eq!(metadata["snapshots_expired"], "");
        drop(lake);
        std::fs::remove_dir_all(&ducklake.dir).unwrap();
    }
}
