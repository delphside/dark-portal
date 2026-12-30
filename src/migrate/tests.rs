//! `dp migrate` against a plain DuckDB file for the lake (the tests cannot load
//! DuckLake), derived from 5.3.7 *What each hook does*.

use super::*;
use crate::collect::clock::FakeClock;
use crate::error::{ExitStatus, Severity, exit_status};
use crate::lake::{Lake, MIGRATIONS};

const NOW: &str = "2026-12-05T09:00:00Z";

/// A data folder whose lake is the plain file `lake/catalog.sqlite`, the path
/// the ad hoc copy reads, so the copy is tested too.
struct World {
    dir: PathBuf,
    backend: Backend,
    clock: FakeClock,
}

impl World {
    fn new(name: &str) -> World {
        let dir = std::env::temp_dir().join(format!("dp-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lake")).unwrap();
        let backend = Backend::PlainFile(crate::lake::catalog_file(&dir));
        World {
            dir,
            backend,
            clock: FakeClock::at(NOW),
        }
    }

    fn record(&self) -> PathBuf {
        self.dir.join("migrate.json")
    }

    fn args(&self, expect: &Checksum) -> MigrateArgs {
        MigrateArgs {
            expect: Some(expect.clone()),
            record: Some(self.record()),
            check: false,
        }
    }

    fn check_args() -> MigrateArgs {
        MigrateArgs {
            expect: None,
            record: None,
            check: true,
        }
    }

    fn run(&self, args: &MigrateArgs) -> Report {
        run_with(&self.dir, &self.backend, args, &self.clock)
    }

    fn catalog(&self) -> PathBuf {
        self.backend.catalog_path()
    }

    fn sum(&self) -> Checksum {
        checksum(&self.catalog()).unwrap()
    }

    fn lake(&self) -> Lake {
        Lake::open(&self.backend, &self.dir.join("tmp")).unwrap()
    }

    fn record_now(&self) -> Record {
        read_record(&self.record()).expect("the record is there")
    }

    /// The lake as an older `dp` left it: only the first `n` migrations.
    fn migrated_to(&self, n: usize) {
        self.lake().migrate_first(n, chrono::Utc::now()).unwrap();
    }

    fn mark_newer_than_dp(&self) {
        self.lake()
            .connection()
            .execute_batch("INSERT INTO meta.migration VALUES (99, 'future', now())")
            .unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn versions(v: &[u32]) -> Vec<serde_json::Value> {
    v.iter().map(|n| (*n).into()).collect()
}

// Migration 7 (5.4.2 *gold*) on a lake an older `dp` left at 6, once.
#[test]
fn dp_migrate_applies_migration_7() {
    let w = World::new("migration-7");
    w.migrated_to(6);
    let report = w.run(&w.args(&w.sum()));
    assert_eq!(report.outcome, Severity::Ok, "{report:#?}");
    assert_eq!(w.record_now().applied, Some(versions(&[7])));
    let report = w.run(&w.args(&w.sum()));
    assert_eq!(report.outcome, Severity::Ok, "{report:#?}");
    assert_eq!(w.record_now().applied, Some(versions(&[])));
}

// `restore-state` leaves the catalog where `applied` is `[]`, so `[]` must mean
// the catalog's bytes are unchanged.
#[test]
fn applied_is_empty_only_where_the_catalog_is_unchanged() {
    let a = Checksum::Sha256("a".repeat(64));
    let b = Checksum::Sha256("b".repeat(64));
    let format = vec![serde_json::json!("catalog-format")];
    assert_eq!(applied_record(&[], &a, &a), Vec::<serde_json::Value>::new());
    assert_eq!(applied_record(&[], &a, &b), format);
    assert_eq!(applied_record(&[], &Checksum::NoCatalog, &b), format);
    assert_eq!(applied_record(&[4, 5], &a, &b), versions(&[4, 5]));
}

fn every_version() -> Vec<u32> {
    MIGRATIONS.iter().map(|m| m.version).collect()
}

// The table's first row, for a lake with no catalog: it matches `no catalog`,
// and "on a fresh lake `dp migrate` creates the catalog".
#[test]
fn a_lake_with_no_catalog_matches_no_catalog_and_is_made_and_migrated() {
    let w = World::new("fresh");
    assert_eq!(w.sum(), Checksum::NoCatalog);
    let report = w.run(&w.args(&Checksum::NoCatalog));
    assert_eq!(report.outcome, Severity::Ok, "{report:#?}");
    assert_eq!(exit_status(&report), ExitStatus::Completed);
    assert!(w.catalog().exists(), "the catalog was created");
    assert_eq!(w.lake().level().unwrap(), Level::Current);
    let record = w.record_now();
    assert_eq!(record.state, MIGRATED);
    assert_eq!(record.before, "no catalog");
    assert_eq!(record.applied, Some(versions(&every_version())));
    assert_eq!(record.checksum, Some(w.sum().to_string()));
}

#[test]
fn a_catalog_matching_sum_applies_what_the_lake_lacks_and_records_it() {
    let w = World::new("behind");
    w.migrated_to(3);
    let before = w.sum();
    let report = w.run(&w.args(&before));
    assert_eq!(exit_status(&report), ExitStatus::Completed, "{report:#?}");
    let record = w.record_now();
    assert_eq!(record.before, before.to_string());
    let after_three: Vec<u32> = every_version().into_iter().filter(|&v| v > 3).collect();
    assert_eq!(record.applied, Some(versions(&after_three)));
    assert_eq!(record.checksum, Some(w.sum().to_string()));
    assert_ne!(w.sum(), before);
    assert_eq!(w.lake().level().unwrap(), Level::Current);
}

#[test]
fn a_lake_already_at_the_level_applies_none_and_records_the_empty_list() {
    let w = World::new("current");
    w.migrated_to(MIGRATIONS.len());
    let before = w.sum();
    let report = w.run(&w.args(&before));
    assert_eq!(exit_status(&report), ExitStatus::Completed, "{report:#?}");
    assert_eq!(report.metadata["applied"], "");
    let record = w.record_now();
    assert_eq!(record.applied, Some(Vec::new()));
    // Nothing was applied, so the catalog's bytes are what they were: the
    // `restore-state` hook leaves such a catalog alone.
    assert_eq!(record.checksum, Some(before.to_string()));
    assert_eq!(w.sum(), before);
}

// The record is made before the lake is touched, and says `migrating` until
// the migrations are done.
#[test]
fn the_record_is_written_as_migrating_before_anything_is_applied() {
    let w = World::new("migrating");
    w.migrated_to(2);
    // A lake that holds a migration this `dp` does not know is refused after the
    // record is written.
    w.mark_newer_than_dp();
    let sum = w.sum();
    let report = w.run(&w.args(&sum));
    assert_eq!(report.reason, "LAKE_NEWER_THAN_DP", "{report:#?}");
    assert_eq!(exit_status(&report), ExitStatus::Fundamental);
    let record = w.record_now();
    assert_eq!(record.state, MIGRATING);
    assert_eq!(record.before, sum.to_string());
    assert_eq!((record.applied, record.checksum), (None, None));
}

#[test]
fn a_record_that_cannot_be_written_stops_the_run_before_the_lake_is_made() {
    let w = World::new("no-record");
    // The record's "folder" is a file.
    std::fs::write(w.dir.join("state"), b"x").unwrap();
    let args = MigrateArgs {
        expect: Some(Checksum::NoCatalog),
        record: Some(w.dir.join("state").join("migrate-7.json")),
        check: false,
    };
    let report = w.run(&args);
    assert_eq!(exit_status(&report), ExitStatus::Fundamental, "{report:#?}");
    assert!(!w.catalog().exists(), "nothing was changed");
}

#[test]
fn the_records_folder_is_made_on_a_fresh_lake() {
    let w = World::new("record-folder");
    let args = MigrateArgs {
        expect: Some(Checksum::NoCatalog),
        record: Some(w.dir.join("state").join("migrate-7.json")),
        check: false,
    };
    assert_eq!(exit_status(&w.run(&args)), ExitStatus::Completed);
    assert!(w.dir.join("state/migrate-7.json").exists());
}

// The table's second row.
#[test]
fn a_catalog_matching_what_the_record_says_it_became_is_left_alone() {
    let w = World::new("again");
    w.migrated_to(3);
    let before = w.sum();
    w.run(&w.args(&before));
    let done = w.sum();
    let record = std::fs::read_to_string(w.record()).unwrap();

    // The hook runs again with the same SUM: the catalog is no longer `SUM`,
    // but it is what the record says it became.
    let report = w.run(&w.args(&before));
    assert_eq!(exit_status(&report), ExitStatus::Completed, "{report:#?}");
    assert_eq!(report.metadata["result"], "already migrated");
    assert_eq!(w.sum(), done, "nothing changed");
    assert_eq!(std::fs::read_to_string(w.record()).unwrap(), record);
}

// The table's third row.
#[test]
fn a_catalog_that_is_neither_does_nothing_and_exits_1() {
    let w = World::new("neither");
    w.migrated_to(3);
    let found = w.sum();
    let other = Checksum::Sha256("0".repeat(64));
    let report = w.run(&w.args(&other));
    assert_eq!(report.reason, "CATALOG_CHANGED", "{report:#?}");
    assert_eq!(exit_status(&report), ExitStatus::Business);
    assert_eq!(exit_status(&report).code(), 1);
    assert_eq!(w.sum(), found, "the catalog is untouched");
    assert!(!w.record().exists(), "no record is made");
    assert_eq!(w.lake().level().unwrap(), Level::Behind);

    // A record of a run that never finished records no checksum after: it is
    // no match either.
    std::fs::write(
        w.record(),
        serde_json::to_string(&Record {
            state: MIGRATING.to_owned(),
            before: found.to_string(),
            applied: None,
            checksum: None,
        })
        .unwrap(),
    )
    .unwrap();
    let report = w.run(&w.args(&other));
    assert_eq!(report.reason, "CATALOG_CHANGED");
    assert_eq!(w.sum(), found);
}

#[test]
fn a_lake_with_no_catalog_does_not_match_a_checksum() {
    let w = World::new("none-vs-sum");
    let report = w.run(&w.args(&Checksum::Sha256("a".repeat(64))));
    assert_eq!(exit_status(&report).code(), 1);
    assert!(!w.catalog().exists(), "none was made");
}

#[test]
fn the_ad_hoc_copy_is_made_after_migrating_whether_or_not_a_migration_was_applied() {
    for (name, to) in [("copy-applied", 2), ("copy-none", MIGRATIONS.len())] {
        let w = World::new(name);
        w.migrated_to(to);
        let sum = w.sum();
        let report = w.run(&w.args(&sum));
        assert_eq!(report.outcome, Severity::Ok, "{report:#?}");
        assert_eq!(
            std::fs::read(crate::adhoc::copy_path(&w.dir)).unwrap(),
            std::fs::read(w.catalog()).unwrap(),
            "{name}: the copy is the catalog as migrated"
        );
    }
}

#[test]
fn a_first_catalog_is_copied_too() {
    let w = World::new("copy-first");
    let report = w.run(&w.args(&Checksum::NoCatalog));
    assert_eq!(report.outcome, Severity::Ok, "{report:#?}");
    assert!(crate::adhoc::copy_path(&w.dir).exists());
}

#[test]
fn a_copy_that_cannot_be_made_is_a_warning_and_the_exit_stays_0() {
    let w = World::new("copy-fails");
    w.migrated_to(2);
    // A journal beside the catalog is a write that did not finish.
    let mut journal = w.catalog().into_os_string();
    journal.push("-journal");
    std::fs::write(&journal, b"x").unwrap();
    let sum = w.sum();
    let report = w.run(&w.args(&sum));
    assert_eq!(report.outcome, Severity::Warning, "{report:#?}");
    assert_eq!(exit_status(&report), ExitStatus::Completed);
    assert_eq!(report.warnings[0].reason, "ADHOC_COPY_FAILED");
    // The migration itself was done and recorded.
    assert_eq!(w.record_now().state, MIGRATED);
    assert_eq!(w.lake().level().unwrap(), Level::Current);
}

// `--check`.
#[test]
fn check_exits_0_at_the_image_level_and_1_behind_or_ahead() {
    let w = World::new("check");
    // No catalog: behind, and none is made.
    let ducklake = Backend::DuckLake {
        data_dir: w.dir.join("fresh"),
    };
    let report = run_with(&w.dir, &ducklake, &World::check_args(), &w.clock);
    assert_eq!(exit_status(&report), ExitStatus::Business, "{report:#?}");
    assert_eq!(report.reason, "LAKE_NOT_AT_IMAGE_LEVEL");
    assert_eq!(report.metadata["lake_level"], "behind");
    assert!(
        !w.dir.join("fresh").exists(),
        "no catalog or folder is made"
    );

    w.migrated_to(3);
    let report = w.run(&World::check_args());
    assert_eq!(report.metadata["lake_level"], "behind");
    assert_eq!(exit_status(&report).code(), 1);

    w.migrated_to(MIGRATIONS.len());
    let report = w.run(&World::check_args());
    assert_eq!(exit_status(&report), ExitStatus::Completed, "{report:#?}");

    w.mark_newer_than_dp();
    let report = w.run(&World::check_args());
    assert_eq!(report.metadata["lake_level"], "ahead");
    assert_eq!(exit_status(&report).code(), 1);
    // 1.10: none of the no answers is an error, so none is logged as one.
    assert_eq!(report.outcome, Severity::No, "{report:#?}");
    assert_eq!(report.error_type, None);
}

// `applied` of the record is `applied_record`'s: a catalog the extension
// changed on attach, with no migration applied, is not `[]`.
#[test]
fn the_record_says_catalog_format_where_the_catalog_changed_and_nothing_was_applied() {
    let w = World::new("catalog-format");
    w.migrated_to(MIGRATIONS.len());
    let sum = w.sum();
    let catalog = w.catalog();
    let report = migrate(
        &w.dir,
        &w.backend,
        &sum,
        &w.record(),
        &w.clock,
        // As the extension's upgrade does: other bytes, no migration.
        &|| {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&catalog)
                .unwrap();
            std::io::Write::write_all(&mut file, b"x").unwrap();
        },
    )
    .unwrap();
    assert_eq!(report.outcome, Severity::Ok, "{report:#?}");
    let record = w.record_now();
    assert_eq!(
        record.applied,
        Some(vec![serde_json::json!("catalog-format")])
    );
    assert_eq!(record.checksum, Some(w.sum().to_string()));
    assert_ne!(record.checksum, Some(sum.to_string()));
}

#[test]
fn check_writes_nothing() {
    let w = World::new("check-writes");
    w.migrated_to(3);
    let sum = w.sum();
    let files = |dir: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = (files(&w.dir), files(&w.dir.join("lake")));
    let report = w.run(&World::check_args());
    assert_eq!(exit_status(&report).code(), 1);
    assert_eq!(w.sum(), sum, "the catalog is byte for byte the same");
    assert_eq!((files(&w.dir), files(&w.dir.join("lake"))), before);
    assert!(!w.record().exists());
    assert!(!crate::adhoc::copy_path(&w.dir).exists());
}

// `SUM` is what `save-state` wrote: a line of `sha256sum`, or `no catalog`.
#[test]
fn sum_is_a_line_of_sha256sum_a_bare_digest_or_no_catalog() {
    let digest = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let sum = Checksum::Sha256(digest.to_owned());
    for text in [
        digest.to_owned(),
        format!("{digest}  catalog.sqlite"),
        format!("{digest} *catalog.sqlite\n"),
        digest.to_uppercase(),
    ] {
        assert_eq!(text.parse::<Checksum>().unwrap(), sum, "{text:?}");
    }
    assert_eq!("no catalog".parse::<Checksum>(), Ok(Checksum::NoCatalog));
    assert_eq!("no catalog\n".parse::<Checksum>(), Ok(Checksum::NoCatalog));
    let short = &digest[1..];
    let not_hex = "zz".repeat(32);
    for bad in ["", "no catalogue", "abc", short, not_hex.as_str()] {
        assert!(bad.parse::<Checksum>().is_err(), "{bad:?}");
    }
}

#[test]
fn the_checksum_is_the_sha256_of_the_file() {
    let dir = std::env::temp_dir().join(format!("dp-migrate-sha-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("catalog.sqlite");
    std::fs::write(&file, b"test").unwrap();
    // `printf test | sha256sum`
    assert_eq!(
        checksum(&file).unwrap().to_string(),
        "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
    );
    std::fs::remove_file(&file).unwrap();
    assert_eq!(checksum(&file).unwrap(), Checksum::NoCatalog);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The lake `dp migrate` made with DuckDB 1.4.5, its catalog in DuckLake's
/// format 0.3.
const LAKE_0_3: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/upgrade/lake-0.3");

/// Copies the files of a folder, and of the folders in it, to another.
fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

// DuckLake itself: only a real catalog shows that nothing but `dp migrate`
// converts it (5.4.2 *The catalog's format*). CI runs it on its own, once
// `cargo run --example install_extensions` has installed the extensions:
// `cargo test --lib older_ducklake -- --ignored`.
#[test]
#[ignore = "needs the DuckDB extensions installed"]
fn a_catalog_an_older_ducklake_wrote_is_converted_by_migrate_and_by_nothing_else() {
    let mut w = World::new("older-ducklake");
    w.backend = Backend::DuckLake {
        data_dir: w.dir.clone(),
    };
    copy_folder(Path::new(LAKE_0_3), w.catalog().parent().unwrap());
    // The catalog holds the data folder it was made with.
    duckdb::Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!(
            "LOAD sqlite; ATTACH '{}' AS c (TYPE sqlite); \
             UPDATE c.ducklake_metadata SET value = '{}/lake/data/' WHERE key = 'data_path';",
            w.catalog().display(),
            w.dir.display()
        ))
        .unwrap();
    let before = w.sum();

    let check = w.run(&World::check_args());
    assert_eq!(check.reason, "LAKE_NOT_AT_IMAGE_LEVEL", "{check:#?}");
    assert_eq!(check.metadata["lake_level"], "behind");
    let Err(Failure::Stop(refused)) = Lake::open_at_level(&w.backend, &w.dir.join("tmp")) else {
        panic!("a job opened an unconverted lake");
    };
    assert_eq!(refused.reason, "LAKE_NOT_AT_IMAGE_LEVEL");
    assert_eq!(w.sum(), before, "neither changed the catalog");

    let report = w.run(&w.args(&before));
    assert_eq!(exit_status(&report), ExitStatus::Completed, "{report:#?}");
    let applied = w.record_now().applied.unwrap();
    assert!(!applied.is_empty(), "the record says the catalog changed");
    assert_ne!(w.sum(), before);
    let check = w.run(&World::check_args());
    assert_eq!(exit_status(&check), ExitStatus::Completed, "{check:#?}");
    let lake = Lake::open_at_level(&w.backend, &w.dir.join("tmp")).unwrap();
    assert_eq!(lake.level().unwrap(), Level::Current);
}
