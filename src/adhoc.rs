//! The copy of the lake's catalog an ad hoc session reads (5.2.7 *The ad hoc
//! copy*, `docs/5.2.7-ad-hoc-analysis.md`; 5.3.2 *An ad hoc session*).
//!
//! There is one copy, `lake/adhoc/catalog.sqlite` under the data folder. The
//! writer that has just committed makes it, while it still holds the VM-wide
//! lock, so no other writer has the catalog open and the copy needs no more
//! than a file copy: SQLite's rollback journal is gone once a commit is, and
//! a catalog with a journal or a write-ahead log beside it is one a write did
//! not finish in, which is not copied.
//!
//! A job's lock is the [`Lock`] that [`refresh`] is given as proof. `dp migrate`
//! is the one writer that takes no lock itself (5.3.7: the deploy's `migrate`
//! hook holds the VM-wide lock around it), so it has no [`Lock`] to give and
//! calls [`refresh_under_hook`], which asks for none: that its caller holds the
//! lock is the hook's promise, and nothing here can check it.
//!
//! The copy is written to a temporary file of the run's own, synced
//! and renamed into place, so a reader opening it sees the whole of the old or
//! of the new file. A session does not keep the shared copy open, since DuckDB
//! reopens a SQLite catalog by path: `deploy/dp-adhoc` copies it into the
//! session's own spill folder at its start.
//!
//! A copy that fails is a warning, `ADHOC_COPY_FAILED`, and never fails the run:
//! the previous copy stays.

use std::path::{Path, PathBuf};

use crate::collect::failure::{Failure, io_failure};
use crate::collect::lock::Lock;
use crate::collect::snapshot::{rename_into_place, sync_file};
use crate::collect::{random_suffix, unique_tag};
use crate::error::{Report, warned};

/// The folder of the copy, beside the catalog. `deploy/dp-adhoc` repeats this
/// path and the copy's name, since a shell script cannot share Rust's.
pub(crate) fn folder(data_dir: &Path) -> PathBuf {
    crate::lake::catalog_file(data_dir)
        .parent()
        .expect("the catalog is in a folder")
        .join("adhoc")
}

/// The copy a session reads: the one place the path is written in Rust.
pub fn copy_path(data_dir: &Path) -> PathBuf {
    folder(data_dir).join("catalog.sqlite")
}

/// The lock file a session's spill folder holds, which `deploy/dp-adhoc`
/// repeats: the launcher holds a shared `flock` on it while it runs, and the
/// daily sweep spares a stale folder whose lock it cannot take.
pub(crate) const SESSION_LOCK: &str = "session.lock";

/// Where `deploy/dp-run` mounts the environment's folder of the ad hoc spill
/// filesystem in `dp daily`'s container, which repeats this path: the sweep
/// reads it as well as the data folder's spill root (docs/5.3.4 *Large
/// tables*). Where nothing is mounted, there is nothing to sweep.
pub(crate) const SPILL_MOUNT: &str = "/adhoc-spill";

/// Whether `name`, in the copy's folder, is a temporary file of a run that was
/// writing the copy.
pub(crate) fn is_temporary(name: &str) -> bool {
    name.strip_prefix("catalog.sqlite.")
        .is_some_and(|rest| rest.ends_with(".tmp"))
}

fn failed(detail: &str) -> Report {
    Report::warning(
        "ADHOC_COPY_FAILED",
        "The catalog could not be copied for ad hoc sessions; the previous copy stays.",
    )
    .with_metadata("detail", detail)
}

fn describe(failure: &Failure) -> String {
    match failure {
        Failure::Stop(report) => format!(
            "{}: {}",
            report.reason,
            report.metadata.get("detail").unwrap_or(&report.message)
        ),
        _ => "the file was removed while it was written".to_owned(),
    }
}

fn copy(data_dir: &Path) -> Result<(), Failure> {
    let source = crate::lake::catalog_file(data_dir);
    // No catalog yet: nothing to copy.
    if !source.exists() {
        return Ok(());
    }
    // A rollback journal or a write-ahead log beside the catalog is a write
    // that did not finish: the file alone is not the catalog.
    for suffix in ["-journal", "-wal"] {
        let mut beside = source.clone().into_os_string();
        beside.push(suffix);
        if Path::new(&beside).exists() {
            return Err(io_failure(
                &std::io::Error::other(format!(
                    "a {} lies beside the catalog: a write did not finish",
                    suffix.trim_start_matches('-')
                )),
                "copying the catalog for ad hoc sessions",
            ));
        }
    }
    let file = copy_path(data_dir);
    let doing = "copying the catalog for ad hoc sessions";
    std::fs::create_dir_all(file.parent().expect("a folder")).map_err(|e| io_failure(&e, doing))?;
    let temporary = file.with_extension(format!(
        "sqlite.{}.tmp",
        unique_tag(std::process::id(), &random_suffix()?)
    ));
    let placed = std::fs::copy(&source, &temporary)
        .map_err(|e| io_failure(&e, doing))
        .map(|_| ())
        .and_then(|()| sync_file(&temporary, "the catalog copy"))
        .and_then(|()| rename_into_place(&temporary, &file, "the catalog copy"));
    if placed.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    placed
}

/// Refreshes the copy, after a commit and under the lock `_held` proves. `Some`
/// is the warning for a copy that failed.
pub(crate) fn refresh(data_dir: &Path, _held: &Lock) -> Option<Report> {
    refresh_under_hook(data_dir)
}

/// [`refresh`] for `dp migrate`, which holds no [`Lock`]: the deploy's `migrate`
/// hook holds the VM-wide lock for the whole command. A caller other than `dp
/// migrate` takes the lock and calls [`refresh`].
pub(crate) fn refresh_under_hook(data_dir: &Path) -> Option<Report> {
    copy(data_dir)
        .err()
        .map(|failure| failed(&describe(&failure)))
}

/// [`refresh`] as a step of `dp hourly`: the report is the warning where the
/// copy failed, and never a failure.
pub(crate) fn step(data_dir: &Path, held: &Lock) -> Report {
    match refresh(data_dir, held) {
        None => Report::ok(),
        Some(warning) => warned(Report::ok(), vec![warning]),
    }
}
