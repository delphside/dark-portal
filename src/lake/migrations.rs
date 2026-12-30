//! The lake's migrations: versioned SQL files under `sql/migrations/`,
//! embedded, applied in order and recorded in `meta.migration`.
//!
//! Each runs in one transaction with its own record, so a migration is applied
//! whole or not at all, and a rerun applies only what the record lacks.
//! `001-meta.sql` makes the record's own table, so before it nothing is
//! recorded.

use std::path::Path;

use chrono::{DateTime, Utc};

use super::{Backend, CATALOG, Lake, NotOpened, lake_failure};
use crate::collect::failure::Failure;
use crate::collect::snapshot::{quoted, timestamp};
use crate::error::{ErrorType, Report};

/// One migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Its place in the order: they are applied by ascending version.
    pub version: u32,
    /// Its file's name without the version.
    pub name: &'static str,
    /// Its SQL.
    pub sql: &'static str,
}

/// Every migration, in order. A new one is a new file and a new line here,
/// never an edit to one applied.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "meta",
        sql: include_str!("../../sql/migrations/001-meta.sql"),
    },
    Migration {
        version: 2,
        name: "silver",
        sql: include_str!("../../sql/migrations/002-silver.sql"),
    },
    Migration {
        version: 3,
        name: "gold",
        sql: include_str!("../../sql/migrations/003-gold.sql"),
    },
    Migration {
        version: 4,
        name: "reference",
        sql: include_str!("../../sql/migrations/004-reference.sql"),
    },
    Migration {
        version: 5,
        name: "day-closed",
        sql: include_str!("../../sql/migrations/005-day-closed.sql"),
    },
    Migration {
        version: 6,
        name: "refresh-move",
        sql: include_str!("../../sql/migrations/006-refresh-move.sql"),
    },
    Migration {
        version: 7,
        name: "item-hour-fill",
        sql: include_str!("../../sql/migrations/007-item-hour-fill.sql"),
    },
];

/// How the lake's migration level stands against the image's: the migrations
/// it has applied against the ones the image embeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The lake has applied exactly the image's migrations.
    Current,
    /// The lake lacks one of them, or DuckLake opens its catalog only by
    /// converting it: a deploy's `migrate` has not run.
    Behind,
    /// The lake holds a migration the image does not know: a newer image
    /// migrated it.
    Ahead,
}

const LEVEL_REASON: &str = "LAKE_NOT_AT_IMAGE_LEVEL";
const LEVEL_MESSAGE: &str =
    "The lake is not at the migration level of this image; only a deploy's migrate changes it.";

impl Level {
    /// The level of a lake that has applied `applied`.
    fn of(applied: &[u32], migrations: &[Migration]) -> Level {
        if applied
            .iter()
            .any(|v| !migrations.iter().any(|m| m.version == *v))
        {
            Level::Ahead
        } else if migrations.iter().any(|m| !applied.contains(&m.version)) {
            Level::Behind
        } else {
            Level::Current
        }
    }

    /// Whether a DuckLake backend has no catalog yet, which no job but `dp
    /// migrate` may make by opening it.
    fn no_catalog(backend: &Backend) -> bool {
        match backend {
            Backend::DuckLake { data_dir } => !super::catalog_file(data_dir).exists(),
            Backend::PlainFile(_) => false,
        }
    }

    /// The failure of a job that finds the lake at another level.
    pub(crate) fn refusal(self) -> Failure {
        Failure::stop(ErrorType::TechnicalFundamental, LEVEL_REASON, LEVEL_MESSAGE)
            .with_metadata("lake_level", self.words())
    }

    /// The answer *no* of `dp migrate --check`, a question answered (1.10 *What
    /// a script's exit status means*): not an error, logged as information,
    /// exit `1`, where a job's refusal is a fatal `2`.
    pub(crate) fn answer(self) -> Report {
        Report::no(LEVEL_REASON, LEVEL_MESSAGE).with_metadata("lake_level", self.words())
    }

    fn words(self) -> &'static str {
        match self {
            Level::Current => "current",
            Level::Behind => "behind",
            Level::Ahead => "ahead",
        }
    }
}

impl Lake {
    /// Applies the migrations the lake lacks, in order, and returns the
    /// versions it applied. Rerun, it applies none.
    ///
    /// # Errors
    ///
    /// *Technical, fundamental* where the lake holds a version this build does
    /// not know (the lake is newer than `dp`); otherwise the migration's own
    /// failure, which leaves it unapplied.
    pub fn migrate(&self, now: DateTime<Utc>) -> Result<Vec<u32>, Failure> {
        self.migrate_with(MIGRATIONS, now)
    }

    /// The lake as an older `dp` left it: only the first `count` migrations
    /// applied.
    #[cfg(test)]
    pub(crate) fn migrate_first(
        &self,
        count: usize,
        now: DateTime<Utc>,
    ) -> Result<Vec<u32>, Failure> {
        self.migrate_with(&MIGRATIONS[..count], now)
    }

    /// As [`migrate`](Lake::migrate), for the given list: a test's own.
    fn migrate_with(
        &self,
        migrations: &[Migration],
        now: DateTime<Utc>,
    ) -> Result<Vec<u32>, Failure> {
        let applied = self.applied_versions()?;
        if let Some(unknown) = applied
            .iter()
            .find(|v| !migrations.iter().any(|m| m.version == **v))
        {
            return Err(Failure::Stop(Box::new(
                Report::fatal(
                    ErrorType::TechnicalFundamental,
                    "LAKE_NEWER_THAN_DP",
                    "The lake holds a migration this version of dp does not know; run a newer dp.",
                )
                .with_metadata("version", unknown.to_string()),
            )));
        }
        let mut done = Vec::new();
        for migration in migrations.iter().filter(|m| !applied.contains(&m.version)) {
            self.begin()?;
            let result = self
                .execute(migration.sql, "applying a migration")
                .and_then(|()| {
                    self.execute(
                        &format!(
                            "INSERT INTO meta.migration VALUES ({}, {}, {});",
                            migration.version,
                            quoted(migration.name),
                            timestamp(now)
                        ),
                        "recording a migration",
                    )
                });
            match result.and_then(|()| self.commit()) {
                Ok(()) => done.push(migration.version),
                Err(failure) => {
                    self.rollback();
                    return Err(failure.with_metadata("migration", migration.version.to_string()));
                }
            }
        }
        Ok(done)
    }

    /// Where the lake's migration level stands against this image's.
    ///
    /// # Errors
    ///
    /// The failure of reading the migration record.
    pub fn level(&self) -> Result<Level, Failure> {
        self.level_in(MIGRATIONS)
    }

    fn level_in(&self, migrations: &[Migration]) -> Result<Level, Failure> {
        let applied = self.applied_versions()?;
        Ok(Level::of(&applied, migrations))
    }

    /// Opens the lake for a job other than `dp migrate`: guard 2 of 5.3.7. Only
    /// `dp migrate` migrates, so a lake at another level than this image's is
    /// refused, and a lake with no catalog is refused without making one.
    ///
    /// # Errors
    ///
    /// *Technical, fundamental* `LAKE_NOT_AT_IMAGE_LEVEL` (exit `2`) where the
    /// lake is behind or ahead; otherwise as [`open`](Lake::open).
    pub fn open_at_level(backend: &Backend, scratch: &Path) -> Result<Lake, Failure> {
        if Level::no_catalog(backend) {
            return Err(Level::Behind.refusal());
        }
        let lake = Lake::open(backend, scratch)?;
        match lake.level()? {
            Level::Current => Ok(lake),
            other => Err(other.refusal()),
        }
    }

    /// The lake's level, opened read-only and writing nothing: `dp migrate
    /// --check`. A lake with no catalog, or with one DuckLake opens only by
    /// converting it, is behind.
    ///
    /// # Errors
    ///
    /// As [`open`](Lake::open).
    pub fn level_of(backend: &Backend) -> Result<Level, Failure> {
        match Lake::open_for_check(backend) {
            Ok(None) | Err(NotOpened::OlderCatalog) => Ok(Level::Behind),
            Ok(Some(lake)) => lake.level(),
            Err(NotOpened::Failed(failure)) => Err(failure),
        }
    }

    /// The lake `--check` reads: attached read-only, so that it can write
    /// nothing; `None` where there is no catalog to read.
    pub(crate) fn open_for_check(backend: &Backend) -> Result<Option<Lake>, NotOpened> {
        if Level::no_catalog(backend) {
            return Ok(None);
        }
        Lake::open_read_only(backend).map(Some)
    }

    /// The versions recorded; none where `meta.migration` is not there yet.
    fn applied_versions(&self) -> Result<Vec<u32>, Failure> {
        let connection = self.connection();
        let present: i64 = connection
            .query_row(
                &format!(
                    "SELECT count(*) FROM information_schema.tables WHERE table_catalog = \
                     {} AND table_schema = 'meta' AND table_name = 'migration'",
                    quoted(CATALOG)
                ),
                [],
                |row| row.get(0),
            )
            .map_err(|e| lake_failure(&e.to_string(), "looking for the migration record"))?;
        if present == 0 {
            return Ok(Vec::new());
        }
        let mut statement = connection
            .prepare("SELECT version FROM meta.migration ORDER BY version")
            .map_err(|e| lake_failure(&e.to_string(), "reading the migration record"))?;
        statement
            .query_map([], |row| row.get::<_, u32>(0))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(|e| lake_failure(&e.to_string(), "reading the migration record"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lake::Backend;

    fn open(name: &str) -> (Lake, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("dp-lake-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lake = Lake::open(
            &Backend::PlainFile(dir.join("lake.duckdb")),
            &dir.join("tmp"),
        )
        .unwrap();
        (lake, dir)
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-26T11:40:00Z")
            .unwrap()
            .to_utc()
    }

    fn tables(lake: &Lake) -> Vec<String> {
        let mut statement = lake
            .connection()
            .prepare(
                "SELECT table_schema || '.' || table_name FROM information_schema.tables \
                 WHERE table_catalog = 'lake' ORDER BY 1",
            )
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn an_empty_lake_gets_every_migration_in_order() {
        let (lake, _dir) = open("empty");
        assert_eq!(lake.migrate(now()).unwrap(), vec![1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(
            tables(&lake),
            [
                "gold.item_day",
                "gold.item_hour",
                "gold.price_level_hour",
                "meta.day_closed",
                "meta.day_expired",
                "meta.gap",
                "meta.migration",
                "meta.processed",
                "reference.item",
                "reference.refresh_move",
                "silver.event",
                "silver.listing_hour",
                "silver.listing_record",
                "silver.live_listing",
            ]
        );
        let recorded: Vec<(u32, String)> = lake
            .connection()
            .prepare("SELECT version, name FROM meta.migration ORDER BY version")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            recorded,
            [
                (1, "meta".to_owned()),
                (2, "silver".to_owned()),
                (3, "gold".to_owned()),
                (4, "reference".to_owned()),
                (5, "day-closed".to_owned()),
                (6, "refresh-move".to_owned()),
                (7, "item-hour-fill".to_owned())
            ]
        );
    }

    #[test]
    fn migration_5_records_the_days_item_day_holds_as_closed() {
        let (lake, _dir) = open("backfill");
        lake.migrate_with(&MIGRATIONS[..4], now()).unwrap();
        lake.connection()
            .execute_batch(
                "INSERT INTO gold.item_day VALUES \
                 (1, DATE '2026-11-20', 1, NULL, 1, 1, 1, 1, 24), \
                 (2, DATE '2026-11-20', 1, NULL, 1, 1, 1, 1, 24), \
                 (1, DATE '2026-11-21', 1, NULL, 1, 1, 1, 1, 24)",
            )
            .unwrap();
        assert_eq!(lake.migrate(now()).unwrap(), vec![5, 6, 7]);
        let days: Vec<String> = lake
            .connection()
            .prepare("SELECT CAST(day AS VARCHAR) FROM meta.day_closed ORDER BY day")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(days, ["2026-11-20", "2026-11-21"]);
    }

    #[test]
    fn a_rerun_applies_nothing_and_keeps_the_data() {
        let (lake, _dir) = open("rerun");
        lake.migrate(now()).unwrap();
        lake.connection()
            .execute_batch("INSERT INTO meta.gap VALUES ('eu-commodities', now(), now())")
            .unwrap();
        assert_eq!(lake.migrate(now()).unwrap(), Vec::<u32>::new());
        let rows: i64 = lake
            .connection()
            .query_row("SELECT count(*) FROM meta.gap", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let records: i64 = lake
            .connection()
            .query_row("SELECT count(*) FROM meta.migration", [], |row| row.get(0))
            .unwrap();
        assert_eq!(records, 7);
    }

    #[test]
    fn a_lake_opened_again_from_its_file_is_not_migrated_twice() {
        let (lake, dir) = open("reopen");
        lake.migrate(now()).unwrap();
        drop(lake);
        let again = Lake::open(
            &Backend::PlainFile(dir.join("lake.duckdb")),
            &dir.join("tmp"),
        )
        .unwrap();
        assert!(again.migrate(now()).unwrap().is_empty());
    }

    #[test]
    fn a_migration_that_fails_leaves_nothing_of_itself() {
        let (lake, _dir) = open("fails");
        lake.migrate(now()).unwrap();
        // Version 8 half-works: its first statement is fine, its second is not.
        let broken = [
            MIGRATIONS[0],
            MIGRATIONS[1],
            MIGRATIONS[2],
            MIGRATIONS[3],
            MIGRATIONS[4],
            MIGRATIONS[5],
            MIGRATIONS[6],
            Migration {
                version: 8,
                name: "broken",
                sql: "CREATE TABLE silver.half (x INTEGER); CREATE TABLE no_such_schema.t (x INTEGER);",
            },
        ];
        let Err(Failure::Stop(report)) = lake.migrate_with(&broken, now()) else {
            panic!("expected a stop");
        };
        assert_eq!(report.metadata["migration"], "8");
        assert!(!tables(&lake).contains(&"silver.half".to_owned()));
        let versions: Vec<u32> = lake
            .connection()
            .prepare("SELECT version FROM meta.migration ORDER BY version")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(versions, [1, 2, 3, 4, 5, 6, 7]);
        // The lake still works after the rollback.
        assert!(lake.migrate(now()).unwrap().is_empty());
    }

    #[test]
    fn a_lake_newer_than_dp_is_refused_as_fundamental() {
        let (lake, _dir) = open("newer");
        lake.migrate(now()).unwrap();
        lake.connection()
            .execute_batch("INSERT INTO meta.migration VALUES (99, 'future', now())")
            .unwrap();
        let Err(Failure::Stop(report)) = lake.migrate(now()) else {
            panic!("expected a stop");
        };
        assert_eq!(report.reason, "LAKE_NEWER_THAN_DP");
        assert_eq!(
            crate::error::exit_status(&report),
            crate::error::ExitStatus::Fundamental
        );
    }

    // Guard 2 (5.3.7 *How a job learns its image*): only `dp migrate` migrates.
    fn refused(result: Result<Lake, Failure>) -> Report {
        match result {
            Err(Failure::Stop(report)) => *report,
            Err(other) => panic!("expected a stop, got {other:?}"),
            Ok(_) => panic!("the lake was opened"),
        }
    }

    #[test]
    fn a_lake_at_the_image_level_is_opened_by_a_job() {
        let (lake, dir) = open("level-current");
        lake.migrate(now()).unwrap();
        drop(lake);
        let backend = Backend::PlainFile(dir.join("lake.duckdb"));
        let lake = Lake::open_at_level(&backend, &dir.join("tmp")).unwrap();
        assert_eq!(lake.level().unwrap(), Level::Current);
    }

    #[test]
    fn a_lake_behind_or_ahead_is_refused_as_fundamental_and_left_as_it_is() {
        let (lake, dir) = open("level-behind");
        lake.migrate_first(3, now()).unwrap();
        drop(lake);
        let backend = Backend::PlainFile(dir.join("lake.duckdb"));
        let report = refused(Lake::open_at_level(&backend, &dir.join("tmp")));
        assert_eq!(report.reason, "LAKE_NOT_AT_IMAGE_LEVEL");
        assert_eq!(report.metadata["lake_level"], "behind");
        assert_eq!(
            crate::error::exit_status(&report),
            crate::error::ExitStatus::Fundamental
        );
        // Not migrated by being opened.
        let lake = Lake::open(&backend, &dir.join("tmp")).unwrap();
        assert_eq!(lake.level().unwrap(), Level::Behind);
        assert_eq!(lake.applied_versions().unwrap(), vec![1, 2, 3]);

        lake.migrate(now()).unwrap();
        lake.connection()
            .execute_batch("INSERT INTO meta.migration VALUES (99, 'future', now())")
            .unwrap();
        drop(lake);
        let report = refused(Lake::open_at_level(&backend, &dir.join("tmp")));
        assert_eq!(report.metadata["lake_level"], "ahead");
    }

    #[test]
    fn a_lake_with_no_migration_record_is_behind() {
        let (lake, _dir) = open("level-empty");
        assert_eq!(lake.level().unwrap(), Level::Behind);
    }

    #[test]
    fn the_level_is_current_only_where_the_applied_are_exactly_the_images() {
        let all: Vec<u32> = MIGRATIONS.iter().map(|m| m.version).collect();
        assert_eq!(Level::of(&all, MIGRATIONS), Level::Current);
        assert_eq!(Level::of(&[], MIGRATIONS), Level::Behind);
        assert_eq!(Level::of(&[1, 2, 3, 5], MIGRATIONS), Level::Behind);
        let unknown = all.iter().max().unwrap() + 1;
        let mut newer = all.clone();
        newer.push(unknown);
        assert_eq!(Level::of(&newer, MIGRATIONS), Level::Ahead);
        // Ahead wins where a lake is both missing one and holding another.
        let mut missing_one = all[..all.len() - 1].to_vec();
        missing_one.push(unknown);
        assert_eq!(Level::of(&missing_one, MIGRATIONS), Level::Ahead);
    }

    #[test]
    fn a_job_opening_a_lake_with_no_catalog_makes_none() {
        let dir = std::env::temp_dir().join(format!("dp-lake-nocatalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let backend = Backend::DuckLake {
            data_dir: dir.join("data"),
        };
        let report = refused(Lake::open_at_level(&backend, &dir.join("tmp")));
        assert_eq!(report.metadata["lake_level"], "behind");
        assert!(!dir.exists(), "no folder, no catalog and no spill");
        assert_eq!(
            Lake::level_of(&backend).unwrap(),
            Level::Behind,
            "and `--check` says behind"
        );
        assert!(!dir.exists());
    }

    #[test]
    fn the_embedded_files_are_numbered_in_order_with_no_gap() {
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(migration.version as usize, index + 1);
            assert!(!migration.sql.trim().is_empty());
        }
    }

    #[test]
    fn no_migration_uses_what_ducklake_lacks() {
        for migration in MIGRATIONS {
            // Words, not substrings: the `default_n` column is no `DEFAULT`.
            let sql = migration.sql.to_uppercase();
            let code: String = sql
                .lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join(" ")
                .replace(|c: char| !(c.is_ascii_alphanumeric() || c == '_'), " ");
            let code = format!(
                " {} ",
                code.split_whitespace().collect::<Vec<_>>().join(" ")
            );
            for banned in [
                "PRIMARY KEY",
                "UNIQUE",
                "CHECK",
                "FOREIGN KEY",
                "REFERENCES",
                "ENUM",
                "CREATE INDEX",
                "CREATE SEQUENCE",
                "DEFAULT",
            ] {
                assert!(
                    !code.contains(&format!(" {banned} ")),
                    "{} uses {banned}",
                    migration.name
                );
            }
        }
    }
}
