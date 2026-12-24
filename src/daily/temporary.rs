//! The temporary files a killed run left in bronze (`*.tmp`).
//!
//! A snapshot or an item file is written under a temporary name and renamed into
//! place, the snapshot's before the lock is taken, so a run still writing one
//! holds no lock that this run could see. It is told by the name's time instead,
//! by [`stale_after`]: a run writes until its work ends, then may wait the lock
//! wait for the lock, then writes. A snapshot's work ends with its hour's retry
//! window and the last request that can start in it; an item run's, with its
//! fetch's end ([`fetch_end`]). Any other `*.tmp` is left by a run that is gone.
//!
//! **The record of refused snapshots** and **the copy of the catalog for ad hoc
//! sessions** are each written under a temporary name of the run's own, which
//! says no time either, so each is told by its age as a spill folder is.
//!
//! **A DuckDB spill folder** ([`crate::lake::Spill`]) is named for its process and a random
//! suffix, and says no time, and a pid says nothing across containers. It is
//! told by its age instead, by [`SPILL_STALE_AFTER`]: no job lives longer than
//! the daily run time limit, so a folder nothing has touched for that and the
//! temporary file margin was left by a run that is gone, and a running one's
//! folder, which its job made, is younger. An ad hoc session's folder is
//! older than that whenever the session is, since it need not spill, so the
//! launcher holds a lock on a file in it while it runs ([`session_running`]);
//! a stale one whose lock is free was left by a crash or a kill.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, NaiveDateTime, Utc};

use crate::collect::failure::{Failure, io_failure};
use crate::collect::window::window_end;
use crate::collect::{bronze_dir, refused};
use crate::items::{fetch_end, items_dir};
use crate::lake::scratch_dir;
use crate::settings::collection::HTTP_TIMEOUT_SNAPSHOT;
use crate::settings::scheduling::{LOCK_WAIT, SPILL_STALE_AFTER, TEMPORARY_FILE_MARGIN};
use crate::transform::bronze::hour_of;

fn chrono_of(duration: Duration) -> ChronoDuration {
    ChronoDuration::from_std(duration).unwrap_or_default()
}

/// The moment after which no run can still be writing a temporary file whose
/// run's work ends at `work_ends`: the lock wait later, when the run has the
/// lock at last, and the temporary file margin more for its write and for the
/// clocks of two jobs. The one place the rule is.
fn stale_after(work_ends: DateTime<Utc>) -> DateTime<Utc> {
    work_ends + chrono_of(LOCK_WAIT) + chrono_of(TEMPORARY_FILE_MARGIN)
}

/// The moment after which no run can still be writing the temporary file
/// `name` in the snapshot folder, or `None` where its name says nothing: its
/// hour's retry window closes, and a request started in it times out.
fn snapshot_writable_until(name: &str) -> Option<DateTime<Utc>> {
    let (file, _) = name.split_once(".parquet.")?;
    hour_of(&format!("{file}.parquet"))
        .map(|hour| stale_after(window_end(hour) + chrono_of(HTTP_TIMEOUT_SNAPSHOT)))
}

/// As [`snapshot_writable_until`], for the item folder: the name is the time
/// the run started, and its fetch ends at [`fetch_end`].
fn items_writable_until(name: &str) -> Option<DateTime<Utc>> {
    let (file, _) = name.split_once(".parquet.")?;
    let started = NaiveDateTime::parse_from_str(file, "%Y-%m-%dT%H%M%S").ok()?;
    Some(stale_after(fetch_end(started.and_utc())))
}

fn clear_in(
    folder: &Path,
    now: DateTime<Utc>,
    writable_until: fn(&str) -> Option<DateTime<Utc>>,
) -> Result<usize, Failure> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io_failure(&e, "reading a bronze folder")),
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".tmp") || writable_until(&name).is_some_and(|until| until > now) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_failure(&e, "removing a temporary file")),
        }
    }
    Ok(removed)
}

/// Removes the temporary files in `folder` that `is_temporary` names and that
/// nothing has touched since [`SPILL_STALE_AFTER`] before `now`, as a spill
/// folder is told: their names say no time. A file whose age cannot be read is
/// left.
fn clear_aged(
    folder: &Path,
    is_temporary: fn(&str) -> bool,
    now: DateTime<Utc>,
) -> Result<usize, Failure> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        // Not there, or something else where the folder belongs: no file of ours.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(0);
        }
        Err(e) => return Err(io_failure(&e, "reading a folder of temporary files")),
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if !is_temporary(&entry.file_name().to_string_lossy())
            || DateTime::<Utc>::from(modified) + chrono_of(SPILL_STALE_AFTER) > now
        {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_failure(&e, "removing a temporary file")),
        }
    }
    Ok(removed)
}

/// What [`clear_stale`] removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Cleared {
    /// Temporary files of bronze.
    pub files: usize,
    /// DuckDB spill folders.
    pub spill_folders: usize,
    /// Stale spill folders spared because an ad hoc session is running in
    /// them.
    pub spill_folders_in_use: usize,
}

/// Whether a spill folder is an ad hoc session's that is running: its lock
/// file is held by the launcher, so it cannot be locked exclusively without
/// waiting. A folder with no lock file, or whose lock is granted, is a job's or
/// one a crash or a kill left. It fails closed: any other error, such as a lock
/// file that cannot be opened or a lock the system cannot give, leaves the
/// folder as a running session's, and is logged.
fn session_running(folder: &Path) -> bool {
    use std::fs::TryLockError;
    let file = folder.join(crate::adhoc::SESSION_LOCK);
    let lock = match std::fs::File::open(&file) {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(e) => {
            tracing::warn!(file = %file.display(), error = %e, "cannot open a spill folder's session lock, so the folder is kept");
            return true;
        }
    };
    match lock.try_lock() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => {
            tracing::warn!(file = %file.display(), error = %e, "cannot try a spill folder's session lock, so the folder is kept");
            true
        }
    }
}

/// Removes the spill folders under `root` that nothing has touched since
/// [`SPILL_STALE_AFTER`] before `now`, except a running ad hoc session's, which
/// its lock spares ([`session_running`]): how many it removed, and how many it
/// spared that were stale. A folder whose age cannot be read is left.
fn clear_spill(root: &Path, now: DateTime<Utc>) -> Result<(usize, usize), Failure> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(io_failure(&e, "reading the DuckDB spill folders")),
    };
    let mut removed = 0;
    let mut spared = 0;
    for entry in entries.flatten() {
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if !entry.path().is_dir()
            || DateTime::<Utc>::from(modified) + chrono_of(SPILL_STALE_AFTER) > now
        {
            continue;
        }
        if session_running(&entry.path()) {
            tracing::info!(
                folder = %entry.file_name().to_string_lossy(),
                "kept the spill folder of a running ad hoc session"
            );
            spared += 1;
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_failure(&e, "removing a DuckDB spill folder")),
        }
    }
    Ok((removed, spared))
}

/// Removes the stale temporary files of bronze's snapshots and items, the stale
/// ones of the record of refused snapshots, and the
/// stale DuckDB spill folders, those of the jobs under the data folder and
/// those of ad hoc sessions under `adhoc_spill`; how many of each.
pub(crate) fn clear_stale(
    data_dir: &Path,
    adhoc_spill: &Path,
    now: DateTime<Utc>,
) -> Result<Cleared, Failure> {
    let (jobs_removed, jobs_spared) = clear_spill(&scratch_dir(data_dir), now)?;
    let (sessions_removed, sessions_spared) = clear_spill(adhoc_spill, now)?;
    let spill_folders = jobs_removed + sessions_removed;
    let spill_folders_in_use = jobs_spared + sessions_spared;
    Ok(Cleared {
        files: clear_in(&bronze_dir(data_dir), now, snapshot_writable_until)?
            + clear_in(&items_dir(data_dir), now, items_writable_until)?
            + clear_aged(&refused::folder(data_dir), refused::is_temporary, now)?
            + clear_aged(
                &crate::adhoc::folder(data_dir),
                crate::adhoc::is_temporary,
                now,
            )?,
        spill_folders,
        spill_folders_in_use,
    })
}
