//! `dp migrate`: the one command that migrates the lake, run by a deploy's
//! `migrate` hook, and its `--check`, run by the `smoke` hook (5.3.7 *What each
//! hook does*, `docs/5.3.7-how-building-releasing-and-deploying-work.md`).
//!
//! **It takes no VM-wide lock**: the hook holds it around the command, which
//! is why the ad hoc copy is made by
//! [`refresh_under_hook`](crate::adhoc::refresh_under_hook). **It reads no
//! secret setting**, only [`LakeConfig`], so the deploy user can run it.
//!
//! `--expect SUM --record FILE` acts on the catalog's checksum ([`Checksum`]),
//! which `save-state` recorded for the copy it took:
//!
//! | The catalog's checksum is | Does | Exits |
//! | --- | --- | --- |
//! | `SUM` | writes `FILE` as *migrating*, converts the catalog's format where it must (5.4.2 *The catalog's format*), applies the migrations the lake lacks, writes `FILE` again with the versions applied and the checksum after, makes the ad hoc copy | `0` |
//! | the checksum `FILE` records after migrating | nothing: the migrations are done | `0` |
//! | neither | nothing | `1` |
//!
//! `FILE` is a JSON object ([`Record`]) that the `restore-state` hook reads:
//! `state` (`migrating` or `migrated`), `before` (the checksum the run acted
//! on), and once migrated `applied` (the versions applied, `[]` for none and a catalog unchanged; see [`Record::applied`]) and
//! `checksum` (the checksum). `--check` writes nothing, opens the lake read-only
//! and answers as a question (1.10 *What a script's exit status means*): `0`
//! at the image's migration level, `1` behind or ahead (`LAKE_NOT_AT_IMAGE_LEVEL`),
//! `2` or more where it could not judge.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use clap::Args;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::collect::failure::{Failure, io_failure};
use crate::collect::snapshot::{rename_into_place, sync_file};
use crate::collect::{Clock, random_suffix, unique_tag};
use crate::config::LakeConfig;
use crate::error::{ErrorType, Report, warned};
use crate::lake::{Backend, Level};
use crate::transform::fatal;

/// The words that stand for the checksum of a lake with no catalog.
const NO_CATALOG: &str = "no catalog";

/// What a checksum of the catalog is: the SHA-256 of the file, or that there is
/// no file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checksum {
    /// The lake has no catalog.
    NoCatalog,
    /// The SHA-256 of the catalog, as 64 lower-case hexadecimal digits.
    Sha256(String),
}

impl FromStr for Checksum {
    type Err = String;

    /// `no catalog`, or the checksum as `sha256sum` writes it for the catalog:
    /// the digest, which may be followed by the file's name.
    fn from_str(text: &str) -> Result<Checksum, String> {
        let text = text.trim();
        if text == NO_CATALOG {
            return Ok(Checksum::NoCatalog);
        }
        let digest = text.split_whitespace().next().unwrap_or("");
        if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Checksum::Sha256(digest.to_ascii_lowercase()))
        } else {
            Err(format!(
                "not a checksum: give `{NO_CATALOG}` or a line of sha256sum"
            ))
        }
    }
}

impl std::fmt::Display for Checksum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Checksum::NoCatalog => f.write_str(NO_CATALOG),
            Checksum::Sha256(digest) => f.write_str(digest),
        }
    }
}

/// The options of `dp migrate`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct MigrateArgs {
    /// The catalog's checksum when the deploy's `save-state` copied it: the
    /// digest of a line of `sha256sum`, or `no catalog`. Migrates only a
    /// catalog that matches, or reports that it already did.
    #[arg(
        long,
        value_name = "SUM",
        requires = "record",
        required_unless_present = "check"
    )]
    pub expect: Option<Checksum>,
    /// The file the run records what it did in, for the deploy's `restore-state`.
    #[arg(long, value_name = "FILE", requires = "expect")]
    pub record: Option<PathBuf>,
    /// Write nothing and take no lock: exit 0 where the lake is at this
    /// image's migration level, 1 where it is behind or ahead, 2 where it
    /// could not tell.
    #[arg(long, conflicts_with_all = ["expect", "record"])]
    pub check: bool,
}

/// What `FILE` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// `migrating` while the migrations are being applied, `migrated` once they
    /// are done.
    pub state: String,
    /// The checksum the run acted on.
    pub before: String,
    /// What was applied: the migration versions (numbers), empty for none, and
    /// the string `catalog-format` where the catalog changed with no migration
    /// applied (the DuckLake extension converted it on attach, as `dp migrate`
    /// asks it to), so that `[]` always means a catalog unchanged. Set once migrated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<Vec<serde_json::Value>>,
    /// The catalog's checksum after the migrations. Set once migrated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

#[cfg(test)]
mod tests;

/// What `applied` holds for a catalog the extension changed with no migration.
const CATALOG_FORMAT: &str = "catalog-format";

const MIGRATING: &str = "migrating";
const MIGRATED: &str = "migrated";

/// Runs `dp migrate` on the production lake.
pub fn run(args: &MigrateArgs, clock: &dyn Clock) -> Report {
    let config = match LakeConfig::from_env() {
        Ok(config) => config,
        Err(report) => return *report,
    };
    let backend = Backend::DuckLake {
        data_dir: config.data_dir.clone(),
    };
    run_with(&config.data_dir, &backend, args, clock)
}

/// As [`run`], on the given backend: a test's way to use a plain DuckDB file,
/// whose checksum is the file's.
pub(crate) fn run_with(
    data_dir: &Path,
    backend: &Backend,
    args: &MigrateArgs,
    clock: &dyn Clock,
) -> Report {
    if args.check {
        return match crate::lake::Lake::level_of(backend) {
            Ok(Level::Current) => Report::ok().with_metadata("lake_level", "current"),
            Ok(other) => other.answer(),
            Err(failure) => fatal(failure),
        };
    }
    let (Some(expect), Some(record)) = (&args.expect, &args.record) else {
        // clap requires both; a caller that builds the options by hand gets this.
        return Report::fatal(
            ErrorType::TechnicalFundamental,
            "MIGRATE_ARGUMENTS_MISSING",
            "dp migrate needs --expect and --record, or --check.",
        );
    };
    match migrate(data_dir, backend, expect, record, clock, &|| {}) {
        Ok(report) => report,
        Err(report) => *report,
    }
}

fn migrate(
    data_dir: &Path,
    backend: &Backend,
    expect: &Checksum,
    record: &Path,
    clock: &dyn Clock,
    after_closing: &dyn Fn(),
) -> Result<Report, Box<Report>> {
    let stop = |failure: Failure| Box::new(fatal(failure));
    let catalog = backend.catalog_path();
    let found = checksum(&catalog).map_err(stop)?;

    if found != *expect {
        let after = read_record(record).and_then(|r| r.checksum);
        if after.as_deref() == Some(found.to_string().as_str()) {
            return Ok(Report::ok()
                .with_metadata("result", "already migrated")
                .with_metadata("checksum", found.to_string()));
        }
        return Err(Box::new(
            Report::fatal(
                ErrorType::Business,
                "CATALOG_CHANGED",
                "The catalog is not the one the deploy copied, and the record shows no finished migration here; nothing is changed.",
            )
            .with_metadata("expected", expect.to_string())
            .with_metadata("found", found.to_string()),
        ));
    }

    // The record first: a kill part-way leaves `migrating`, which says the lake
    // may be half way.
    let mut state = Record {
        state: MIGRATING.to_owned(),
        before: found.to_string(),
        applied: None,
        checksum: None,
    };
    write_record(record, &state).map_err(stop)?;

    let applied = {
        let lake = crate::lake::Lake::open_converting(backend, &crate::lake::scratch_dir(data_dir))
            .map_err(stop)?;
        lake.migrate(clock.now()).map_err(stop)?
        // The lake is closed here, before the catalog is hashed and copied.
    };

    // A test's place to change the catalog as the extension does, once the lake
    // is closed and before the catalog is hashed.
    after_closing();
    let after = checksum(&catalog).map_err(stop)?;
    state.state = MIGRATED.to_owned();
    // The record says what changed the catalog: with no migration applied but
    // other bytes, the extension changed it on attach, and `restore-state` must
    // not take `[]` to mean it was left alone.
    state.applied = Some(applied_record(&applied, &found, &after));
    state.checksum = Some(after.to_string());
    write_record(record, &state).map_err(stop)?;

    let report = Report::ok()
        .with_metadata("result", "migrated")
        .with_metadata(
            "applied",
            applied
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
        )
        .with_metadata("checksum", after.to_string());
    // A copy that cannot be made is a warning, and the deploy goes on.
    Ok(match crate::adhoc::refresh_under_hook(data_dir) {
        None => report,
        Some(warning) => {
            warning.log();
            warned(report, vec![warning])
        }
    })
}

/// What the record's `applied` holds: the versions applied, and
/// [`CATALOG_FORMAT`] where none was applied and the catalog's bytes changed.
fn applied_record(applied: &[u32], before: &Checksum, after: &Checksum) -> Vec<serde_json::Value> {
    let mut changes: Vec<serde_json::Value> = applied.iter().map(|v| (*v).into()).collect();
    if applied.is_empty() && before != after {
        changes.push(CATALOG_FORMAT.into());
    }
    changes
}

/// The catalog's checksum: the SHA-256 of the file, read in blocks, or that it
/// is not there.
fn checksum(catalog: &Path) -> Result<Checksum, Failure> {
    let doing = "reading the catalog to checksum it";
    let mut file = match std::fs::File::open(catalog) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Checksum::NoCatalog),
        Err(e) => return Err(io_failure(&e, doing)),
    };
    let mut hasher = Sha256::new();
    let mut block = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut block).map_err(|e| io_failure(&e, doing))?;
        if n == 0 {
            break;
        }
        hasher.update(&block[..n]);
    }
    Ok(Checksum::Sha256(format!("{:x}", hasher.finalize())))
}

/// `FILE`'s record, or `None` where it is not there or is not a record.
fn read_record(path: &Path) -> Option<Record> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Writes `FILE` whole: to a temporary file of the run's own, synced and renamed
/// into place, so the hook never reads half of it.
fn write_record(path: &Path, record: &Record) -> Result<(), Failure> {
    let doing = "writing the migration record";
    // The record's folder, `state/` of the data folder, is not there on a fresh
    // lake.
    if let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder).map_err(|e| io_failure(&e, doing))?;
    }
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(format!(
        ".{}.tmp",
        unique_tag(std::process::id(), &random_suffix()?)
    ));
    let temporary = path.with_file_name(name);
    let mut text = serde_json::to_string(record).expect("a record is JSON");
    text.push('\n');
    let placed = std::fs::write(&temporary, text)
        .map_err(|e| io_failure(&e, doing))
        .and_then(|()| sync_file(&temporary, "the migration record"))
        .and_then(|()| rename_into_place(&temporary, path, "the migration record"));
    if placed.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    // A file gone under the run is no business of the lake's.
    placed.map_err(|failure| match failure {
        Failure::Gone => Failure::unexpected(
            "MIGRATION_RECORD_GONE",
            "The migration record's temporary file was removed before it was renamed into place.",
        ),
        other => other,
    })
}
