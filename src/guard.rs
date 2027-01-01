//! Guard 1 of 5.3.7 *How a job learns its image*
//! (`docs/5.3.7-how-building-releasing-and-deploying-work.md`): what a writing
//! job reads, once it holds the VM-wide lock and before any work, to know that
//! no deploy, restore or rollback is changing the host and that it runs the
//! image the host runs.
//!
//! `dp-run` mounts the run folder and passes `DP_RUN_DIR`, `DP_STATE_FILE` and
//! `DP_RUN_IMAGE` ([`RunContext`]). A run with no `DP_STATE_FILE`, such as a
//! deploy hook's, reads the state as `changing`: it is a run that no state says
//! may write. Guard 2, the level of the lake, is
//! [`Lake::open_at_level`](crate::lake::Lake::open_at_level); `dp probe` runs
//! neither guard, and `dp migrate` neither.
//!
//! [`take`] is the lock and guard 1 together, for a job that exits `75` on a
//! state that holds jobs off; [`take_waiting`] is `dp collect`'s, which waits
//! the *changing wait* first.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::collect::Clock;
use crate::collect::failure::{Failure, io_failure};
use crate::collect::lock::{self, Lock};
use crate::config::Config;
use crate::error::ErrorType;
use crate::settings::scheduling::{CHANGING_WAIT, LOCK_WAIT};

/// The error of a `75` that a deploy's change of the image causes, which a
/// retry on the same image cannot help: `dp daily`'s retry ends on it, and
/// `dp-run` starts the job again on the new image.
pub const IMAGE_CHANGED: &str = "IMAGE_CHANGED";

/// How often `dp collect` looks at the state again while it waits. An
/// implementation detail: the wait itself is the changing wait setting.
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// The name of the line of `current.env` that names `dp`'s image.
const IMAGE_LINE: &str = "TURPIN_IMAGE_DP";

/// The file of the run folder that names the image.
const CURRENT_ENV: &str = "current.env";

/// What `dp-run` tells the job about the run folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunContext {
    /// No `DP_STATE_FILE`: a run no state admits (a deploy hook's), which
    /// reads as `changing`.
    Unmounted,
    /// `dp-run`'s run folder, mounted read-only.
    Mounted {
        /// `DP_STATE_FILE`: the path of `state`.
        state_file: PathBuf,
        /// `DP_RUN_DIR`: the folder `current.env` is in.
        run_dir: PathBuf,
        /// `DP_RUN_IMAGE`: the image `dp-run` chose, which this job runs on.
        run_image: String,
    },
}

/// The state, which the run folder's `state` holds and Turpin writes, matched by
/// its start (5.3.7's *Terms used here*).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// `none`: nothing is deployed.
    None,
    /// `preparing: STEP`: a deploy has not yet changed what jobs run on.
    Preparing,
    /// `changing: deploy STEP` or `changing: rollback STEP`.
    Changing,
    /// `finished`.
    Finished,
    /// `restored`.
    Restored,
    /// `failed, no previous deploy`: a first deploy failed and was undone.
    FailedNoPreviousDeploy,
    /// `failed: the restore did not complete`.
    FailedRestore,
}

impl State {
    /// The state a line of `state` says, or `None` for a line that is none of
    /// them.
    pub fn parse(line: &str) -> Option<State> {
        let line = line.trim();
        // The longer names first: `failed, no previous deploy` and `failed: ...`
        // share a start, and `none` is no start of another.
        const STARTS: [(&str, State); 7] = [
            ("none", State::None),
            ("preparing", State::Preparing),
            ("changing", State::Changing),
            ("finished", State::Finished),
            ("restored", State::Restored),
            ("failed, no previous deploy", State::FailedNoPreviousDeploy),
            ("failed: the restore did not complete", State::FailedRestore),
        ];
        STARTS
            .iter()
            .find(|(start, _)| line.starts_with(start))
            .map(|(_, state)| *state)
    }

    /// Whether the state holds jobs off: a change is under way, or a restore
    /// left the lake in a state a person must settle.
    fn holds_jobs_off(self) -> bool {
        matches!(self, State::Changing | State::FailedRestore)
    }

    /// Whether the state says there is no image to run.
    fn has_no_image(self) -> bool {
        matches!(self, State::None | State::FailedNoPreviousDeploy)
    }
}

/// Why guard 1 did not let the job go on.
#[derive(Debug)]
pub enum Refusal {
    /// The state holds jobs off: `dp collect` waits, the others exit `75`.
    Changing,
    /// Any other refusal, which ends the job.
    Stop(Failure),
}

impl Refusal {
    /// The failure that ends the job.
    pub fn into_failure(self) -> Failure {
        match self {
            Refusal::Changing => Failure::stop(
                ErrorType::TechnicalBlip,
                "DEPLOY_CHANGING",
                "A deploy is changing the host; the job is tried again.",
            ),
            Refusal::Stop(failure) => failure,
        }
    }
}

fn stop(error_type: ErrorType, reason: &str, message: &str) -> Refusal {
    Refusal::Stop(Failure::stop(error_type, reason, message))
}

/// Guard 1 for the run `context` describes, without the lock: the caller holds
/// it. `Ok` where the job may go on.
///
/// # Errors
///
/// [`Refusal::Changing`] where the state is `changing` or
/// `failed: the restore did not complete`, or there is no state file;
/// *technical, blip* `IMAGE_CHANGED` where `current.env` names another image
/// than the job runs on; *technical, fundamental* where there is no image yet
/// (`none` or `failed, no previous deploy`, or no image line in `current.env`)
/// or the files cannot be read or understood.
pub fn check(context: &RunContext) -> Result<(), Refusal> {
    let RunContext::Mounted {
        state_file,
        run_dir,
        run_image,
    } = context
    else {
        return Err(Refusal::Changing);
    };
    let text = std::fs::read_to_string(state_file)
        .map_err(|e| Refusal::Stop(io_failure(&e, "reading the state of the deploy")))?;
    let Some(state) = State::parse(&text) else {
        return Err(stop(
            ErrorType::TechnicalFundamental,
            "STATE_UNKNOWN",
            "The deploy's state is none that dp knows; look at the run folder's state file.",
        ));
    };
    if state.holds_jobs_off() {
        return Err(Refusal::Changing);
    }
    if state.has_no_image() {
        return Err(no_image());
    }
    match current_image(run_dir)? {
        Some(current) if current == *run_image => Ok(()),
        Some(_) => Err(Refusal::Stop(Failure::stop(
            ErrorType::TechnicalBlip,
            IMAGE_CHANGED,
            "A deploy, restore or rollback finished since the job started, and the host runs another image; the job is started again on it.",
        ))),
        None => Err(no_image()),
    }
}

fn no_image() -> Refusal {
    stop(
        ErrorType::TechnicalFundamental,
        "NO_IMAGE_YET",
        "No deploy has made an image for the host to run yet.",
    )
}

/// The image `current.env` in `run_dir` names, or `None` where the file or its
/// line is missing.
fn current_image(run_dir: &Path) -> Result<Option<String>, Refusal> {
    let text = match std::fs::read_to_string(run_dir.join(CURRENT_ENV)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(Refusal::Stop(io_failure(
                &e,
                "reading the image the host runs",
            )));
        }
    };
    Ok(image_in(&text))
}

/// The value of the `TURPIN_IMAGE_DP` line of a `current.env`.
fn image_in(text: &str) -> Option<String> {
    // As `dp-run` reads it, `sed -n 's/^TURPIN_IMAGE_DP=\(.*\)$/\1/p' | head -n 1`:
    // the first such line, its value whole, with no trimming.
    text.split('\n')
        .find_map(|line| line.strip_prefix(IMAGE_LINE)?.strip_prefix('='))
        .map(str::to_owned)
        .filter(|value| !value.is_empty())
}

/// Takes the VM-wide lock and runs guard 1 under it: a refusal releases the
/// lock and is the failure that ends the job.
///
/// # Errors
///
/// The lock's (`75` where it is held past the lock wait), or guard 1's.
pub fn take(config: &Config, clock: &dyn Clock) -> Result<Lock, Failure> {
    let held = lock::acquire(&config.lock_file, LOCK_WAIT, clock)?;
    match check(&config.run) {
        Ok(()) => Ok(held),
        Err(refusal) => Err(refusal.into_failure()),
    }
}

/// As [`take`], for `dp collect`: where the state holds jobs off it releases the
/// lock and looks again each minute, until the changing wait is over, then
/// follows guard 1 again.
///
/// # Errors
///
/// As [`take`].
pub fn take_waiting(config: &Config, clock: &dyn Clock) -> Result<Lock, Failure> {
    let end = clock.now() + chrono::Duration::from_std(CHANGING_WAIT).unwrap_or_default();
    loop {
        let held = lock::acquire(&config.lock_file, LOCK_WAIT, clock)?;
        match check(&config.run) {
            Ok(()) => return Ok(held),
            Err(Refusal::Changing) if clock.now() < end => {
                drop(held);
                tracing::info!(
                    "a deploy is changing the host; waiting before the lock is taken again"
                );
                clock.sleep(CHECK_EVERY);
            }
            Err(refusal) => return Err(refusal.into_failure()),
        }
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    //! A run folder in a test's own folder.

    use super::*;

    /// The image a test's job runs on.
    pub(crate) const IMAGE: &str = "registry.invalid/dp@sha256:aaaa";

    /// A mounted run folder under `dir`, its state `state` and `current.env`
    /// naming `current` (none for no file), the job running on [`IMAGE`].
    pub(crate) fn mounted(dir: &Path, state: &str, current: Option<&str>) -> RunContext {
        let run_dir = dir.join("run");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(run_dir.join("state"), format!("{state}\n")).unwrap();
        match current {
            Some(image) => {
                std::fs::write(run_dir.join(CURRENT_ENV), format!("{IMAGE_LINE}={image}\n"))
                    .unwrap();
            }
            None => {
                let _ = std::fs::remove_file(run_dir.join(CURRENT_ENV));
            }
        }
        RunContext::Mounted {
            state_file: run_dir.join("state"),
            run_dir,
            run_image: IMAGE.to_owned(),
        }
    }

    /// A run folder at `finished` on the image the job runs on: the state in
    /// which a job goes on.
    pub(crate) fn finished(dir: &Path) -> RunContext {
        mounted(dir, "finished", Some(IMAGE))
    }

    /// Every way guard 1 refuses a job, as `(what, the run, the error's reason,
    /// the exit status)`, for each writing job's test of it. The run folders are
    /// made under `dir`, a folder to each.
    pub(crate) fn refusals(
        dir: &Path,
    ) -> Vec<(String, RunContext, &'static str, crate::error::ExitStatus)> {
        use crate::error::ExitStatus::{Blip, Fundamental};
        const OTHER: &str = "registry.invalid/dp@sha256:bbbb";
        let mut all = vec![(
            "no state file".to_owned(),
            RunContext::Unmounted,
            "DEPLOY_CHANGING",
            Blip,
        )];
        let cases: [(&str, Option<&str>, &str, crate::error::ExitStatus); 7] = [
            ("changing: deploy 7", Some(IMAGE), "DEPLOY_CHANGING", Blip),
            ("changing: rollback 2", Some(IMAGE), "DEPLOY_CHANGING", Blip),
            (
                "failed: the restore did not complete",
                Some(IMAGE),
                "DEPLOY_CHANGING",
                Blip,
            ),
            ("finished", Some(OTHER), IMAGE_CHANGED, Blip),
            ("none", Some(IMAGE), "NO_IMAGE_YET", Fundamental),
            (
                "failed, no previous deploy",
                None,
                "NO_IMAGE_YET",
                Fundamental,
            ),
            ("restored", None, "NO_IMAGE_YET", Fundamental),
        ];
        for (n, (state, current, reason, exit)) in cases.into_iter().enumerate() {
            let folder = dir.join(format!("refusal-{n}"));
            all.push((
                format!("{state} / {current:?}"),
                mounted(&folder, state, current),
                reason,
                exit,
            ));
        }
        all
    }

    /// Rewrites the state of a mounted run folder, as Turpin does between a job's
    /// reads.
    pub(crate) fn set_state(context: &RunContext, state: &str) {
        let RunContext::Mounted { state_file, .. } = context else {
            panic!("an unmounted run has no state file");
        };
        std::fs::write(state_file, format!("{state}\n")).unwrap();
    }

    /// A clock on which a deploy ends: after `waits` waits, the state becomes
    /// `then`. Every wait is the fake clock's, and takes no real time.
    pub(crate) struct DeployEnds<'a> {
        pub(crate) inner: crate::collect::clock::FakeClock,
        context: &'a RunContext,
        waits: std::cell::Cell<usize>,
        after: usize,
        then: &'a str,
    }

    impl<'a> DeployEnds<'a> {
        pub(crate) fn new(
            rfc3339: &str,
            context: &'a RunContext,
            after: usize,
            then: &'a str,
        ) -> DeployEnds<'a> {
            DeployEnds {
                inner: crate::collect::clock::FakeClock::at(rfc3339),
                context,
                waits: std::cell::Cell::new(0),
                after,
                then,
            }
        }
    }

    impl Clock for DeployEnds<'_> {
        fn now(&self) -> chrono::DateTime<chrono::Utc> {
            self.inner.now()
        }

        fn sleep(&self, duration: Duration) {
            self.inner.sleep(duration);
            self.waits.set(self.waits.get() + 1);
            if self.waits.get() == self.after {
                set_state(self.context, self.then);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{DeployEnds, IMAGE, finished, mounted, set_state};
    use super::*;
    use crate::collect::clock::FakeClock;
    use crate::error::{ExitStatus, exit_status};
    use crate::guard::Refusal;

    const START: &str = "2026-11-26T11:35:00Z";
    const OTHER: &str = "registry.invalid/dp@sha256:bbbb";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dp-guard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config(dir: &Path, run: RunContext) -> Config {
        Config {
            env: "test".into(),
            data_dir: dir.join("data"),
            blizzard_client_id: "id".into(),
            blizzard_client_secret: crate::config::Secret::new("s"),
            bucket: None,
            bucket_access: None,
            lock_file: dir.join("dp.lock"),
            adhoc_memory_limit: "1GB".into(),
            adhoc_threads: 1,
            run,
            restarted: false,
        }
    }

    /// What `check` says, as the report's reason and the exit status; `None`
    /// where the job goes on, `"WAIT"` where the state holds jobs off.
    fn verdict(context: &RunContext) -> Option<(String, ExitStatus)> {
        match check(context) {
            Ok(()) => None,
            Err(Refusal::Changing) => Some(("WAIT".to_owned(), ExitStatus::Blip)),
            Err(Refusal::Stop(Failure::Stop(report))) => {
                Some((report.reason.clone(), exit_status(&report)))
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }

    // 5.3.7 *Terms used here*: the state is the line in `state`, matched by
    // its start.
    #[test]
    fn a_state_is_matched_by_the_start_of_its_line() {
        let states = [
            ("none", State::None),
            ("preparing: pre-deploy", State::Preparing),
            ("changing: deploy 7", State::Changing),
            ("changing: rollback 2", State::Changing),
            ("finished", State::Finished),
            ("restored", State::Restored),
            ("failed, no previous deploy", State::FailedNoPreviousDeploy),
            ("failed: the restore did not complete", State::FailedRestore),
            ("finished\n", State::Finished),
        ];
        for (line, state) in states {
            assert_eq!(State::parse(line), Some(state), "{line:?}");
        }
        for line in ["", "Finished", "failed", "failed: the disk", "running"] {
            assert_eq!(State::parse(line), None, "{line:?}");
        }
    }

    // Guard 1's bullets.
    #[test]
    fn the_states_that_let_a_job_go_on_and_those_that_do_not() {
        let dir = folder("states");
        // `preparing`, `finished` and `restored` on the image the job runs on.
        for state in ["preparing: pre-deploy", "finished", "restored"] {
            assert_eq!(verdict(&mounted(&dir, state, Some(IMAGE))), None, "{state}");
        }
        // `changing` and a failed restore hold jobs off, whatever the image.
        for state in [
            "changing: deploy 7",
            "changing: rollback 2",
            "failed: the restore did not complete",
        ] {
            for current in [Some(IMAGE), Some(OTHER), None] {
                assert_eq!(
                    verdict(&mounted(&dir, state, current)),
                    Some(("WAIT".to_owned(), ExitStatus::Blip)),
                    "{state} {current:?}"
                );
            }
        }
        // `none` and `failed, no previous deploy`: there is no image, exit 2.
        for state in ["none", "failed, no previous deploy"] {
            assert_eq!(
                verdict(&mounted(&dir, state, Some(IMAGE))),
                Some(("NO_IMAGE_YET".to_owned(), ExitStatus::Fundamental)),
                "{state}"
            );
        }
    }

    #[test]
    fn a_run_with_no_state_file_reads_as_changing() {
        assert_eq!(
            verdict(&RunContext::Unmounted),
            Some(("WAIT".to_owned(), ExitStatus::Blip))
        );
    }

    #[test]
    fn another_image_in_current_env_is_a_75_with_the_error_image_changed() {
        let dir = folder("image");
        let run = mounted(&dir, "finished", Some(OTHER));
        assert_eq!(
            verdict(&run),
            Some((IMAGE_CHANGED.to_owned(), ExitStatus::Blip))
        );
        assert_eq!(IMAGE_CHANGED, "IMAGE_CHANGED");
    }

    // As `dp-run`'s sed reads it: the first line, the value whole, no trimming.
    #[test]
    fn the_image_is_read_as_dp_run_reads_it_with_no_trimming() {
        assert_eq!(
            image_in("TURPIN_IMAGE_DP=a@sha256:1\n"),
            Some("a@sha256:1".into())
        );
        assert_eq!(image_in("TURPIN_IMAGE_DP= a \n"), Some(" a ".into()));
        assert_eq!(
            image_in("TURPIN_IMAGE_DP=first\nTURPIN_IMAGE_DP=second\n"),
            Some("first".into())
        );
        assert_eq!(image_in(" TURPIN_IMAGE_DP=x\n"), None);
        // A value with trailing white space is not the image the job runs on.
        let dir = folder("untrimmed");
        let run = mounted(&dir, "finished", Some(&format!("{IMAGE} ")));
        assert_eq!(
            verdict(&run),
            Some((IMAGE_CHANGED.to_owned(), ExitStatus::Blip))
        );
    }

    #[test]
    fn current_env_missing_or_without_its_line_is_no_image_yet() {
        let dir = folder("no-line");
        let run = mounted(&dir, "finished", None);
        let expected = Some(("NO_IMAGE_YET".to_owned(), ExitStatus::Fundamental));
        assert_eq!(verdict(&run), expected);
        let RunContext::Mounted { run_dir, .. } = &run else {
            unreachable!()
        };
        std::fs::write(
            run_dir.join("current.env"),
            "TURPIN_IMAGE_OTHER=x@sha256:1\n",
        )
        .unwrap();
        assert_eq!(verdict(&run), expected);
        // The line is found among others, and an empty value is no image.
        std::fs::write(
            run_dir.join("current.env"),
            format!("TURPIN_IMAGE_OTHER=x\nTURPIN_IMAGE_DP={IMAGE}\n"),
        )
        .unwrap();
        assert_eq!(verdict(&run), None);
        std::fs::write(run_dir.join("current.env"), "TURPIN_IMAGE_DP=\n").unwrap();
        assert_eq!(verdict(&run), expected);
    }

    #[test]
    fn an_unreadable_or_unknown_state_is_fundamental_not_a_wait() {
        let dir = folder("unknown");
        let run = mounted(&dir, "mystery", Some(IMAGE));
        assert_eq!(
            verdict(&run),
            Some(("STATE_UNKNOWN".to_owned(), ExitStatus::Fundamental))
        );
        let RunContext::Mounted { state_file, .. } = &run else {
            unreachable!()
        };
        std::fs::remove_file(state_file).unwrap();
        assert_eq!(
            verdict(&run),
            Some(("LOCAL_IO_FAILED".to_owned(), ExitStatus::Fundamental))
        );
    }

    #[test]
    fn take_gives_the_lock_where_the_job_may_go_on_and_none_where_it_may_not() {
        let dir = folder("take");
        let clock = FakeClock::at(START);
        let ok = config(&dir, finished(&dir));
        let held = take(&ok, &clock).unwrap();
        // Held: a second taker waits out the lock wait.
        assert!(lock::acquire(&ok.lock_file, Duration::ZERO, &clock).is_err());
        drop(held);

        // Refused: no wait for the deploy, a `75`, and the lock released.
        let changing = config(&dir, mounted(&dir, "changing: deploy 7", Some(IMAGE)));
        let Err(Failure::Stop(report)) = take(&changing, &clock) else {
            panic!("expected a stop");
        };
        assert_eq!(report.reason, "DEPLOY_CHANGING");
        assert_eq!(exit_status(&report), ExitStatus::Blip);
        assert!(clock.slept().is_empty(), "no job but collect waits");
        assert!(lock::acquire(&ok.lock_file, Duration::ZERO, &clock).is_ok());
    }

    // The jobs' table: guard 1 runs *after* the lock.
    #[test]
    fn the_state_is_read_only_once_the_lock_is_held() {
        let dir = folder("order");
        let clock = FakeClock::at(START);
        // The state would refuse with `NO_IMAGE_YET`; the lock comes first.
        let cfg = config(&dir, mounted(&dir, "none", None));
        let _other = lock::acquire(&cfg.lock_file, Duration::ZERO, &clock).unwrap();
        let Err(Failure::Stop(report)) = take(&cfg, &clock) else {
            panic!("expected a stop");
        };
        assert_eq!(report.reason, "LOCK_WAIT_EXPIRED");
    }

    #[test]
    fn collect_waits_a_minute_at_a_time_with_the_lock_released_until_the_deploy_ends() {
        let dir = folder("wait");
        let run = mounted(&dir, "changing: deploy 7", Some(IMAGE));
        let cfg = config(&dir, run.clone());
        let clock = DeployEnds::new(START, &run, 3, "finished");
        let held = take_waiting(&cfg, &clock).expect("the deploy ended inside the wait");
        assert_eq!(clock.inner.slept(), vec![Duration::from_secs(60); 3]);
        drop(held);

        // The lock is free while it waits: another job gets it on each wait.
        struct Probing<'a>(FakeClock, &'a Path);
        impl Clock for Probing<'_> {
            fn now(&self) -> chrono::DateTime<chrono::Utc> {
                self.0.now()
            }
            fn sleep(&self, d: Duration) {
                assert!(
                    lock::acquire(self.1, Duration::ZERO, &self.0).is_ok(),
                    "the lock is released while the job waits"
                );
                self.0.sleep(d);
            }
        }
        set_state(&run, "changing: deploy 8");
        let probing = Probing(FakeClock::at(START), &cfg.lock_file);
        assert!(take_waiting(&cfg, &probing).is_err());
    }

    #[test]
    fn collect_still_changing_after_the_changing_wait_is_a_75() {
        let dir = folder("wait-out");
        let run = mounted(&dir, "failed: the restore did not complete", Some(IMAGE));
        let cfg = config(&dir, run);
        let clock = FakeClock::at(START);
        let Err(Failure::Stop(report)) = take_waiting(&cfg, &clock) else {
            panic!("expected a stop");
        };
        assert_eq!(report.reason, "DEPLOY_CHANGING");
        assert_eq!(exit_status(&report), ExitStatus::Blip);
        let waited: Duration = clock.slept().iter().sum();
        assert_eq!(waited, CHANGING_WAIT, "20 minutes in minutes");
        assert!(clock.slept().iter().all(|d| *d == Duration::from_secs(60)));
        assert!(lock::acquire(&cfg.lock_file, Duration::ZERO, &clock).is_ok());
    }

    #[test]
    fn collect_does_not_wait_for_a_state_that_waiting_cannot_change() {
        let dir = folder("no-wait");
        let clock = FakeClock::at(START);
        for (state, current, reason) in [
            ("none", Some(IMAGE), "NO_IMAGE_YET"),
            ("finished", Some(OTHER), IMAGE_CHANGED),
        ] {
            let cfg = config(&dir, mounted(&dir, state, current));
            let Err(Failure::Stop(report)) = take_waiting(&cfg, &clock) else {
                panic!("expected a stop");
            };
            assert_eq!(report.reason, reason);
        }
        assert!(clock.slept().is_empty());
    }

    #[test]
    fn collect_after_the_wait_follows_guard_1_again() {
        // The deploy ends in the last minute, on another image.
        let dir = folder("wait-then-image");
        let run = mounted(&dir, "changing: deploy 7", Some(OTHER));
        let cfg = config(&dir, run.clone());
        let clock = DeployEnds::new(START, &run, 2, "finished");
        let Err(Failure::Stop(report)) = take_waiting(&cfg, &clock) else {
            panic!("expected a stop");
        };
        assert_eq!(report.reason, IMAGE_CHANGED);
        assert_eq!(clock.inner.slept().len(), 2);
    }
}
