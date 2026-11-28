//! `dp collect`: the current hour's EU commodities snapshot into bronze, as
//! 5.2.1 *The snapshot*, `docs/5.2.1-collection.md` sets
//! it out.
//!
//! The run's pivot is the rename of the hour's file into place, under the
//! VM-wide lock: before it nothing is kept but a temporary file named for the
//! run, and after it the hour is collected for good.
//!
//! The run is [`run`]; every wait and the time go through a [`Clock`], and
//! Blizzard's base URLs through [`Endpoints`], so a test stubs both.

pub(crate) mod backoff;
pub mod blizzard;
pub mod clock;
pub(crate) mod failure;
pub mod lock;
pub(crate) mod refused;
pub(crate) mod session;
pub mod snapshot;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod token;
pub mod window;

use std::fs::File;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

pub use blizzard::Endpoints;
pub use clock::{Clock, SystemClock};

use backoff::Backoff;
use blizzard::Blizzard;
use failure::{Failure, io_failure};
use session::Session;

use crate::config::Config;
use crate::error::{ErrorType, Report, warned};
use crate::settings::collection::{
    POLL_INTERVAL, REFRESH_WINDOW_END, REFRESH_WINDOW_START, REGION,
};
use crate::settings::collection::{SNAPSHOT_SHARE_LEAST_PERCENT, SNAPSHOT_TOO_SMALL_RUN};
use crate::settings::scheduling::LOCK_WAIT;
use crate::types::Hour;
use lock::Lock;

/// Runs `dp collect`. The report is the run's result: `Ok` where the hour is
/// collected, now or before, and a fatal otherwise, which
/// [`exit_status`](crate::error::exit_status) turns into the exit.
pub fn run(config: &Config, clock: &dyn Clock, endpoints: Endpoints) -> Report {
    run_keeping(config, clock, endpoints).0
}

/// As [`run`], handing back the VM-wide lock where the run took it for its
/// rename, still held: `dp hourly` keeps it through the steps after. A run
/// that took none (the hour was collected already, or it failed before the
/// rename) hands back `None`.
pub fn run_keeping(
    config: &Config,
    clock: &dyn Clock,
    endpoints: Endpoints,
) -> (Report, Option<Lock>) {
    let mut kept = None;
    let report = run_hooked_keeping(config, clock, Blizzard::new(endpoints), &|| {}, &mut kept);
    (report, kept)
}

#[cfg(test)]
fn run_with(config: &Config, clock: &dyn Clock, blizzard: Blizzard) -> Report {
    run_hooked(config, clock, blizzard, &|| {})
}

/// As [`run_with`], calling `before_lock` once the snapshot is written and
/// before the lock is taken: a test's place to play another run.
#[cfg(test)]
fn run_hooked(
    config: &Config,
    clock: &dyn Clock,
    blizzard: Blizzard,
    before_lock: &dyn Fn(),
) -> Report {
    run_hooked_keeping(config, clock, blizzard, before_lock, &mut None)
}

fn run_hooked_keeping(
    config: &Config,
    clock: &dyn Clock,
    blizzard: Blizzard,
    before_lock: &dyn Fn(),
    kept: &mut Option<Lock>,
) -> Report {
    match collect(config, clock, &blizzard, before_lock, kept) {
        Ok(report) => report,
        Err(report) => *report,
    }
}

/// The folder an hour's file goes in.
pub(crate) fn bronze_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("bronze/commodities").join(REGION)
}

/// What one attempt at the snapshot found.
enum Attempt {
    /// Blizzard has not refreshed yet.
    NotYet,
    /// The hour's file is written under its temporary name, from a snapshot
    /// last modified at the time given.
    Written(Written),
}

/// What a written attempt found, for the run's warnings.
struct Written {
    /// The served `last-modified`.
    last_modified: DateTime<Utc>,
    /// The listing field names the parser does not know.
    unknown_fields: Vec<String>,
    /// The warnings of the size check: files of earlier hours that could not
    /// be read, and a real drop kept.
    size_warnings: Vec<Report>,
}

fn collect(
    config: &Config,
    clock: &dyn Clock,
    blizzard: &Blizzard,
    before_lock: &dyn Fn(),
    kept: &mut Option<Lock>,
) -> Result<Report, Box<Report>> {
    let hour = window::current_hour(clock.now());
    let window_end = window::window_end(hour);
    let dir = bronze_dir(&config.data_dir);
    let file = dir.join(window::file_name(hour));
    let hour_label = window::file_name(hour);
    let hour_text = crate::transform::bronze::hour_name(hour);
    // Named for the run (its pid, which is not unique across containers, and
    // a random suffix), so two runs in one hour never share a file.
    let temporary = dir.join(temporary_name(
        &hour_label,
        std::process::id(),
        &random_suffix().map_err(unwrap_stop)?,
    ));

    let done = |what: &str| {
        Report::ok()
            .with_metadata("hour", hour_text.clone())
            .with_metadata("result", what)
    };

    // 1. A collected hour is done, so a rerun does nothing.
    if file.exists() {
        return Ok(done("already collected"));
    }
    std::fs::create_dir_all(&dir)
        .map_err(|e| unwrap_stop(io_failure(&e, "creating the bronze folder")))?;

    let mut session = Session::new(config, clock, blizzard);

    // 2 to 5, until the hour is written or the retry window closes.
    let mut backoff = Backoff::new();
    let mut last: Option<Report>;
    let mut retries: u32 = 0;
    // False where the temporary file was cleared by a run that collected the
    // hour first; the hour must then be in place once the lock is held.
    let mut written = true;
    let mut found: Option<Written> = None;
    loop {
        let wait = match attempt(
            &mut session,
            hour,
            &temporary,
            &crate::lake::scratch_dir(&config.data_dir),
            &config.data_dir,
            clock,
        ) {
            Ok(Attempt::Written(snapshot)) => {
                found = Some(snapshot);
                break;
            }
            Err(Failure::Gone) => {
                written = false;
                break;
            }
            Ok(Attempt::NotYet) => {
                backoff.reset();
                last = Some(
                    Report::error(
                        ErrorType::TechnicalBlip,
                        "SNAPSHOT_NOT_REFRESHED",
                        "Blizzard's snapshot is still from before the current hour.",
                    )
                    .with_metadata("hour", hour_text.clone()),
                );
                POLL_INTERVAL
            }
            Err(Failure::Retry { report, after }) => {
                report.log();
                retries += 1;
                let wait = backoff.wait(after);
                last = Some(*report);
                wait
            }
            Err(Failure::Stop(report)) => return Err(report),
            Err(Failure::Refused) => unreachable!("a refusal is handled in the attempt"),
        };
        if clock.now() + wait >= window_end {
            return Err(Box::new(window_closed(&hour_text, last)));
        }
        clock.sleep(wait);
    }

    before_lock();
    // The pivot: the lock is held from the rename, and released where the run
    // ends, or kept by the caller.
    let taken = lock::acquire(&config.lock_file, LOCK_WAIT, clock);
    // The file is this run's own and is not the hour's yet: where the lock is
    // not had, or the hour is collected, it goes (X6).
    if taken.is_err() || file.exists() {
        let _ = std::fs::remove_file(&temporary);
    }
    *kept = Some(taken.map_err(unwrap_stop)?);
    if file.exists() {
        return Ok(done("already collected"));
    }
    if !written {
        return Err(Box::new(temporary_gone()));
    }
    snapshot::rename_into_place(&temporary, &file, "the snapshot file").map_err(unwrap_stop)?;
    // The hour is collected, so a temporary file of this hour that is not
    // this run's is left by a run that was killed, or lost the race.
    clear_stale(&dir, &hour_label, &temporary);
    tracing::info!(hour = %hour_text, "collected the snapshot");
    // Nothing failed, but each of these is for a person to look at: each is
    // logged here and kept on the report.
    let mut warnings = Vec::new();
    let mut report = done("collected");
    if retries > 0 {
        warnings.push(
            Report::warning(
                "COLLECTED_AFTER_RETRIES",
                "The hour was collected after retrying Blizzard.",
            )
            .with_metadata("hour", hour_text.clone())
            .with_metadata("retries", retries.to_string()),
        );
        report = report.with_metadata("retries", retries.to_string());
    }
    if let Some(snapshot) = found {
        let past = refresh_past_hour(snapshot.last_modified);
        report = report.with_metadata("refresh_past_hour", clock_text(past));
        if !refresh_as_expected(past) {
            warnings.push(refresh_time_moved(&hour_text, past));
        }
        warnings.extend(snapshot.size_warnings.iter().cloned());
        if !snapshot.unknown_fields.is_empty() {
            warnings.push(field_new(&hour_text, &snapshot.unknown_fields));
        }
    }
    for warning in &warnings {
        warning.log();
    }
    Ok(warned(report, warnings))
}

/// How long past its hour a `last-modified` is.
fn refresh_past_hour(last_modified: DateTime<Utc>) -> std::time::Duration {
    let hour = Hour::containing(last_modified);
    (last_modified - hour.start().expect("an hour in range"))
        .to_std()
        .unwrap_or_default()
}

/// A time past the hour as `mm:ss`.
pub(crate) fn clock_text(past: std::time::Duration) -> String {
    format!("{:02}:{:02}", past.as_secs() / 60, past.as_secs() % 60)
}

/// Whether a refresh is inside the expected refresh window, its ends included.
pub(crate) fn refresh_as_expected(past: std::time::Duration) -> bool {
    (REFRESH_WINDOW_START..=REFRESH_WINDOW_END).contains(&past)
}

/// Blizzard refreshed the snapshot outside the expected window.
fn refresh_time_moved(hour_label: &str, past: std::time::Duration) -> Report {
    Report::warning(
        "REFRESH_TIME_MOVED",
        "Blizzard refreshed the snapshot at a minute past the hour outside the expected window.",
    )
    .with_metadata("hour", hour_label)
    .with_metadata("refresh_past_hour", clock_text(past))
    .with_metadata("window_start", clock_text(REFRESH_WINDOW_START))
    .with_metadata("window_end", clock_text(REFRESH_WINDOW_END))
}

/// The snapshot has listing fields the parser does not know.
fn field_new(hour_label: &str, fields: &[String]) -> Report {
    Report::warning(
        "SNAPSHOT_FIELD_NEW",
        "A snapshot listing has a field dp does not know; it is ignored.",
    )
    .with_metadata("hour", hour_label)
    .with_metadata("fields", fields.join(","))
}

/// What makes a name one run's own: its `pid`, which is not unique across
/// containers, and `random` ([`random_suffix`]). The one scheme, which a
/// temporary file and a DuckDB spill folder ([`crate::lake::Spill`]) share.
pub(crate) fn unique_tag(pid: u32, random: &str) -> String {
    format!("{pid}-{random}")
}

/// The temporary name of an hour's file for a run: its `pid` and `random`.
pub(crate) fn temporary_name(hour_file: &str, pid: u32, random: &str) -> String {
    format!("{hour_file}.{}.tmp", unique_tag(pid, random))
}

/// 16 hex characters from the kernel's random source.
pub(crate) fn random_suffix() -> Result<String, Failure> {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|e| io_failure(&e, "reading random bytes"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The run's temporary file is gone and the hour is not in place: something
/// other than a run that collected the hour removed it.
fn temporary_gone() -> Report {
    Report::fatal(
        ErrorType::TechnicalFundamental,
        "TEMPORARY_FILE_GONE",
        "The snapshot's temporary file was removed and the hour is not collected; run again.",
    )
}

/// Removes the temporary files of an hour other than `own`, which are left by
/// a run that was killed or lost the race. Called under the lock, after the
/// hour's file is in place, so a run still writing one finds the hour
/// collected when it takes the lock.
fn clear_stale(dir: &Path, hour_file: &str, own: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_temporary = name.starts_with(&format!("{hour_file}.")) && name.ends_with(".tmp");
        if is_temporary && entry.path() != own {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The retry window closed before the hour was collected: a gap, exit `75`.
fn window_closed(hour_label: &str, last: Option<Report>) -> Report {
    let mut report = Report::fatal(
        ErrorType::TechnicalBlip,
        "RETRY_WINDOW_CLOSED",
        "The retry window closed before the hour was collected; the hour is a gap.",
    )
    .with_metadata("hour", hour_label);
    if let Some(cause) = last {
        report = report.with_cause(cause);
    }
    report
}

/// A [`Failure`] that must stop the run, as its report.
fn unwrap_stop(failure: Failure) -> Box<Report> {
    match failure {
        Failure::Stop(report) => report,
        Failure::Retry { report, .. } => report,
        Failure::Gone => Box::new(temporary_gone()),
        Failure::Refused => Box::new(Report::fatal(
            ErrorType::TechnicalFundamental,
            "TOKEN_REFUSED",
            "Blizzard refused the access token.",
        )),
    }
}

/// One pass of steps 2 to 5: token, request, `last-modified`, and parse.
fn attempt(
    session: &mut Session<'_>,
    hour: Hour,
    temporary: &Path,
    scratch: &Path,
    data_dir: &Path,
    clock: &dyn Clock,
) -> Result<Attempt, Failure> {
    // Steps 2 and 3: the request, with a new token taken once where a cached
    // one is refused.
    let response = session
        .request(&mut || Ok(()), &|blizzard, token| blizzard.snapshot(token))
        .map_err(|staged| staged.failure)?;
    let fetched_at: DateTime<Utc> = clock.now();

    let served = Hour::containing(response.last_modified);
    if served.0 < hour.0 {
        return Ok(Attempt::NotYet);
    }
    if served.0 == hour.0 + 1 {
        return Err(Failure::Stop(Box::new(
            Report::fatal(
                ErrorType::TechnicalBlip,
                "HOUR_IS_A_GAP",
                "Blizzard has moved on to the next hour; the current hour is a gap.",
            )
            .with_metadata("last_modified", response.last_modified.to_rfc3339()),
        )));
    }
    if served.0 > hour.0 + 1 {
        return Err(Failure::Stop(Box::new(
            Report::fatal(
                ErrorType::TechnicalFundamental,
                "CLOCK_WRONG",
                "Blizzard's snapshot is two or more hours ahead; the host's clock is wrong.",
            )
            .with_metadata("last_modified", response.last_modified.to_rfc3339()),
        )));
    }

    let meta = snapshot::SnapshotMeta {
        previous: None,
        small_allowed: false,
        hour: hour.start().expect("an hour in range"),
        last_modified: response.last_modified,
        fetched_at,
    };
    let (previous, unreadable) = previous_held(data_dir, hour)?;
    let (record, record_error) = match refused::read(data_dir) {
        Ok(record) => (record, None),
        Err(detail) => (Vec::new(), Some(detail)),
    };
    let in_a_row = refused::small_before(&record, hour) + 1;
    let meta = snapshot::SnapshotMeta {
        previous,
        small_allowed: in_a_row >= SNAPSHOT_TOO_SMALL_RUN,
        ..meta
    };
    // Raised whether the hour is kept or refused.
    let mut size_warnings: Vec<Report> = unreadable
        .iter()
        .map(|file| previous_unreadable(file, previous))
        .collect();
    if let Some(detail) = record_error {
        size_warnings.push(record_unreadable(&detail));
    }
    let summary = match snapshot::write_parquet(response.body, &meta, temporary, scratch) {
        Ok(summary) => summary,
        Err(Failure::Stop(report)) => {
            let mut report = *report;
            if report.reason == "SNAPSHOT_TOO_SMALL" {
                // An empty snapshot is a gap that counts for nothing and
                // ends nothing; a small one is the next hour of the run.
                let empty = report.metadata["listings"] == "0";
                if !empty {
                    report = report.with_metadata("refused_in_a_row", in_a_row.to_string());
                }
                if let Err(failure) = refused::refuse(data_dir, hour, empty, &record) {
                    return Err(refusal_unrecorded(failure, report, size_warnings));
                }
            }
            for warning in &size_warnings {
                warning.log();
            }
            return Err(Failure::Stop(Box::new(warned(report, size_warnings))));
        }
        Err(other) => return Err(other),
    };
    refused::clear(data_dir);
    tracing::info!(rows = summary.rows, "parsed the snapshot");
    if summary.small {
        size_warnings.push(shrank(
            &crate::transform::bronze::hour_name(hour),
            summary.rows,
            previous,
        ));
    }
    Ok(Attempt::Written(Written {
        last_modified: response.last_modified,
        unknown_fields: summary.unknown_fields.into_iter().collect(),
        size_warnings,
    }))
}

/// The record of refused snapshots could not be read, so the run starts again.
/// The record of a refusal could not be written: the failure is the run's, and
/// it keeps the refusal's metadata and the run's warnings.
fn refusal_unrecorded(failure: Failure, refusal: Report, warnings: Vec<Report>) -> Failure {
    let Failure::Stop(report) = failure else {
        return failure;
    };
    let mut report = *report;
    for (key, value) in &refusal.metadata {
        if !report.metadata.contains_key(key) {
            report = report.with_metadata(key, value);
        }
    }
    let report = report.with_metadata("refused_reason", &refusal.reason);
    for warning in &warnings {
        warning.log();
    }
    Failure::Stop(Box::new(warned(report, warnings)))
}

fn record_unreadable(detail: &str) -> Report {
    Report::warning(
        "REFUSED_RECORD_UNREADABLE",
        "The record of refused snapshots could not be read, so the run of small hours starts again.",
    )
    .with_metadata("detail", detail)
}

/// An earlier hour's file could not be read, so the snapshot was judged
/// against the hour before it, or none.
fn previous_unreadable(file: &str, used: Option<snapshot::Previous>) -> Report {
    let report = Report::warning(
        "PREVIOUS_HOUR_UNREADABLE",
        "A bronze file of an earlier hour could not be read, so the snapshot's size was judged against an earlier one.",
    )
    .with_metadata("file", file);
    match used {
        Some(p) => {
            report.with_metadata("compared_with", crate::transform::bronze::hour_name(p.hour))
        }
        None => report,
    }
}

/// A snapshot under the share was kept after the run of hours in a row.
fn shrank(hour: &str, listings: u64, previous: Option<snapshot::Previous>) -> Report {
    let mut report = Report::warning(
        "SNAPSHOT_SHRANK",
        &format!(
            "The snapshot has fewer listings than {SNAPSHOT_SHARE_LEAST_PERCENT}% of the last held hour's for {SNAPSHOT_TOO_SMALL_RUN} hours in a row, so it is kept as a real drop and is the yardstick from now."
        ),
    )
    .with_metadata("hour", hour)
    .with_metadata("listings", listings.to_string())
    .with_metadata("share", format!("{SNAPSHOT_SHARE_LEAST_PERCENT}%"))
    .with_metadata("run", SNAPSHOT_TOO_SMALL_RUN.to_string());
    if let Some(p) = previous {
        report = report
            .with_metadata("previous_listings", p.listings.to_string())
            .with_metadata("previous_hour", crate::transform::bronze::hour_name(p.hour));
    }
    report
}

/// The latest hour bronze holds before `hour` whose file can be read, with its
/// listing count, and the names of the later files before `hour` that could
/// not be. A folder that cannot be read, or DuckDB failing to open, fails the
/// run (`bronze::hours` says how); with no readable file there is no earlier
/// hour. A file of an hour after `hour` is not an earlier one.
fn previous_held(
    data_dir: &Path,
    hour: Hour,
) -> Result<(Option<snapshot::Previous>, Vec<String>), Failure> {
    previous_held_with(data_dir, hour, duckdb::Connection::open_in_memory)
}

/// [`previous_held`], DuckDB opened by `open`.
fn previous_held_with(
    data_dir: &Path,
    hour: Hour,
    open: impl FnOnce() -> duckdb::Result<duckdb::Connection>,
) -> Result<(Option<snapshot::Previous>, Vec<String>), Failure> {
    let mut earlier: Vec<Hour> = crate::transform::bronze::hours(data_dir)?
        .into_iter()
        .filter(|h| *h < hour)
        .collect();
    earlier.reverse();
    let connection = open().map_err(|e| {
        Failure::stop(
            ErrorType::TechnicalFundamental,
            "PREVIOUS_HOUR_READ_FAILED",
            "DuckDB could not be opened to read the bronze files of the earlier hours.",
        )
        .with_metadata("detail", e.to_string())
    })?;
    let mut unreadable = Vec::new();
    for held in earlier {
        let file = crate::transform::bronze::path(data_dir, held);
        let counted: Result<i64, _> = connection.query_row(
            &format!(
                "SELECT count(*) FROM read_parquet({})",
                snapshot::quoted(&file.to_string_lossy())
            ),
            [],
            |row| row.get(0),
        );
        match counted.ok().and_then(|n| u64::try_from(n).ok()) {
            Some(listings) => {
                return Ok((
                    Some(snapshot::Previous {
                        hour: held,
                        listings,
                    }),
                    unreadable,
                ));
            }
            None => unreadable.push(window::file_name(held)),
        }
    }
    Ok((None, unreadable))
}

#[cfg(test)]
mod tests;
