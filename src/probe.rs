//! `dp probe`: once a day, asks Blizzard when the commodities snapshot was last
//! refreshed and warns where that is newer than the hour before's snapshot, so
//! a move to refreshing more often than hourly is seen
//! (5.2.1 *When Blizzard's response changes*, `docs/5.2.1-collection.md`).
//!
//! The hourly poll cannot see it: it runs at :35 and always meets the :31
//! refresh. The probe runs at a minute well away from it, reads bronze and
//! asks Blizzard for the header alone. It writes no bronze, takes no lock and
//! no cached token (it takes a token of its own, so it never races the hourly
//! run for the cache file), and never fails: whatever it meets is a warning.

use chrono::{DateTime, Utc};
use duckdb::Connection;

use crate::collect::blizzard::{Blizzard, Probed};
use crate::collect::failure::Failure;
use crate::collect::snapshot::last_modified_of;
use crate::collect::{Clock, Endpoints, bronze_dir, window};
use crate::config::Config;
use crate::error::{Report, warned};
use crate::settings::collection::REFRESH_INTERVAL_LEAST;
use crate::types::Hour;

/// Runs `dp probe`. The report is `Ok`, or a warning: never a failure.
pub fn run(config: &Config, clock: &dyn Clock, endpoints: Endpoints) -> Report {
    run_with(config, clock, &Blizzard::new(endpoints))
}

pub(crate) fn run_with(config: &Config, clock: &dyn Clock, blizzard: &Blizzard) -> Report {
    let report = match probe(config, clock, blizzard) {
        Ok(report) => report,
        Err(failure) => failed(failure),
    };
    for warning in &report.warnings {
        warning.log();
    }
    report
}

/// What the probe met, as a warning: it never fails a run.
fn failed(failure: Failure) -> Report {
    let (reason, message) = match &failure {
        Failure::Stop(report) | Failure::Retry { report, .. } => {
            (report.reason.clone(), report.message.clone())
        }
        Failure::Refused => (
            "TOKEN_REFUSED".to_owned(),
            "Blizzard refused the access token.".to_owned(),
        ),
        Failure::Gone => ("FILE_GONE".to_owned(), "A file was removed.".to_owned()),
    };
    let warning = Report::warning(
        "PROBE_FAILED",
        "The refresh probe could not read bronze or ask Blizzard.",
    )
    .with_metadata("cause", reason)
    .with_metadata("cause_message", message);
    warned(Report::ok(), vec![warning])
}

fn probe(config: &Config, clock: &dyn Clock, blizzard: &Blizzard) -> Result<Report, Failure> {
    let now = clock.now();
    let previous = Hour(Hour::containing(now).0 - 1);
    let file = bronze_dir(&config.data_dir).join(window::file_name(previous));
    let hour_label = crate::transform::bronze::hour_name(previous);
    let report = Report::ok().with_metadata("hour", hour_label.clone());

    let connection = Connection::open_in_memory()
        .map_err(|e| crate::collect::snapshot::duckdb_failure(&e.to_string()))?;
    // A file that is not there is an hour missed, and nothing to compare; one
    // that is there and cannot be read is a failure.
    let collected = last_modified_of(&connection, &file).map_err(|detail| {
        Failure::unexpected(
            "BRONZE_READ_FAILED",
            "DuckDB could not read the hour before's bronze file.",
        )
        .with_metadata("detail", detail)
    })?;
    let Some(collected) = collected else {
        return Ok(report.with_metadata("result", "no snapshot of the hour before to compare"));
    };
    let token = blizzard.token(
        &config.blizzard_client_id,
        &config.blizzard_client_secret,
        now,
    )?;
    let report = report.with_metadata("collected_last_modified", collected.to_rfc3339());
    match blizzard.snapshot_probe(&token, collected)? {
        Probed::Modified(latest) if refreshed_more_often_than_hourly(collected, latest) => {
            Ok(warned(
                report
                    .with_metadata("latest_last_modified", latest.to_rfc3339())
                    .with_metadata("result", "refreshed since"),
                vec![refreshed_more_often(&hour_label, collected, latest)],
            ))
        }
        Probed::Modified(latest) => Ok(report
            .with_metadata("latest_last_modified", latest.to_rfc3339())
            .with_metadata("result", "not newer")),
        Probed::NotModified => Ok(report.with_metadata("result", "not newer")),
    }
}

/// Whether the latest snapshot is newer than the hour before's by less than
/// the least about an hour: a refresh that has only moved a few minutes into
/// the hour is newer by about an hour.
fn refreshed_more_often_than_hourly(collected: DateTime<Utc>, latest: DateTime<Utc>) -> bool {
    latest > collected
        && (latest - collected)
            .to_std()
            .is_ok_and(|between| between < REFRESH_INTERVAL_LEAST)
}

/// Blizzard's latest snapshot is newer than the hour before's.
fn refreshed_more_often(
    hour_label: &str,
    collected: DateTime<Utc>,
    latest: DateTime<Utc>,
) -> Report {
    Report::warning(
        "REFRESH_MORE_OFTEN",
        "Blizzard's snapshot was refreshed since the hour before's was; it is refreshed more often than hourly.",
    )
    .with_metadata("hour", hour_label)
    .with_metadata("collected_last_modified", collected.to_rfc3339())
    .with_metadata("latest_last_modified", latest.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::blizzard::Timeouts;
    use crate::collect::clock::FakeClock;
    use crate::collect::lock;
    use crate::collect::test_support::{SECRET, Stub, TOKEN, http_date};
    use crate::error::{ExitStatus, Severity, exit_status};
    use crate::transform::test_support::{World, l};
    use std::time::Duration;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, ResponseTemplate};

    /// The probe at 12:05 of the day the test world's hours are on, after the
    /// hour before's snapshot, last modified :31:40, was collected.
    const AT_1205: &str = "2026-11-20T12:05:00Z";
    const COLLECTED: &str = "2026-11-20T11:31:40Z";

    /// A transform world with the stub Blizzard's client secret.
    fn empty_world(name: &str) -> World {
        let mut w = World::new(&format!("probe-{name}"));
        w.config.blizzard_client_secret = crate::config::Secret::new(SECRET);
        w
    }

    /// A world whose bronze holds hour 11, and a stub Blizzard with a token.
    fn world(name: &str) -> (World, Stub) {
        world_collected(name, COLLECTED)
    }

    /// As [`world`], hour 11 last modified at `collected`.
    fn world_collected(name: &str, collected: &str) -> (World, Stub) {
        let w = empty_world(name);
        w.snapshot_modified(11, &[l(1, 100, 1)], Some(collected));
        let stub = Stub::new();
        stub.token_ok(5);
        (w, stub)
    }

    fn mount(stub: &Stub, template: ResponseTemplate) {
        mount_since(stub, COLLECTED, template);
    }

    /// Answers the conditional request made `since` the time collected.
    fn mount_since(stub: &Stub, since: &str, template: ResponseTemplate) {
        stub.mount(
            Mock::given(method("GET"))
                .and(path("/data/wow/auctions/commodities"))
                .and(query_param("namespace", "dynamic-eu"))
                .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
                // The conditional request, with the time collected.
                .and(IfModifiedSince(http_date(since)))
                .respond_with(template),
        );
    }

    /// The request's `If-Modified-Since`, whole: wiremock's own header
    /// matcher splits a date at its comma.
    struct IfModifiedSince(String);

    impl wiremock::Match for IfModifiedSince {
        fn matches(&self, request: &wiremock::Request) -> bool {
            let got = request
                .headers
                .get("if-modified-since")
                .map(|value| value.to_str().unwrap_or_default().to_owned());
            got.as_deref() == Some(self.0.as_str())
        }
    }

    fn modified(at: &str) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .insert_header("last-modified", http_date(at).as_str())
            .set_body_string(r#"{"auctions":[]}"#)
    }

    fn probe_at(w: &World, stub: &Stub) -> Report {
        let clock = FakeClock::at(AT_1205);
        run(&w.config, &clock, stub.endpoints())
    }

    #[test]
    fn nothing_newer_is_a_run_with_no_warning() {
        let (w, stub) = world("not-modified");
        mount(&stub, ResponseTemplate::new(304));

        let report = probe_at(&w, &stub);
        assert_eq!(report.outcome, Severity::Ok, "{report:?}");
        assert_eq!(report.metadata["result"], "not newer");
        assert!(report.warnings.is_empty());
        assert_eq!(stub.requests("GET"), 1);
    }

    #[test]
    fn a_server_that_ignores_the_condition_and_gives_the_same_time_is_not_newer() {
        let (w, stub) = world("same");
        mount(&stub, modified(COLLECTED));
        let report = probe_at(&w, &stub);
        assert_eq!(report.outcome, Severity::Ok, "{report:?}");
        assert_eq!(report.metadata["result"], "not newer");
    }

    #[test]
    fn a_snapshot_refreshed_since_warns_refresh_more_often_with_both_times() {
        let (w, stub) = world("newer");
        mount(&stub, modified("2026-11-20T12:01:10Z"));

        let report = probe_at(&w, &stub);

        assert_eq!(exit_status(&report), ExitStatus::Completed);
        assert_eq!(report.reason, "REFRESH_MORE_OFTEN");
        let [warning] = report.warnings.as_slice() else {
            panic!("one warning: {report:?}");
        };
        assert_eq!(
            warning.metadata["collected_last_modified"],
            "2026-11-20T11:31:40+00:00"
        );
        assert_eq!(
            warning.metadata["latest_last_modified"],
            "2026-11-20T12:01:10+00:00"
        );
        assert_eq!(warning.metadata["hour"], "2026-11-20T11");
    }

    #[test]
    fn a_snapshot_newer_by_less_than_about_an_hour_warns_and_one_newer_by_about_an_hour_does_not() {
        // The least about an hour is 50 minutes, the setting's. What is newer
        // by less is a refresh between the hourly ones.
        for (name, collected, latest, warns) in [
            ("one-second", COLLECTED, "2026-11-20T11:31:41Z", true),
            ("half-hourly", COLLECTED, "2026-11-20T12:01:40Z", true),
            ("under", COLLECTED, "2026-11-20T12:21:39Z", true),
            ("least", COLLECTED, "2026-11-20T12:21:40Z", false),
            ("an-hour", COLLECTED, "2026-11-20T12:31:40Z", false),
            // The day an hourly refresh moves to :02, the hour before's was
            // :31:40: it warns once, and the next day's does not (below).
            ("day-of-the-move", COLLECTED, "2026-11-20T12:02:00Z", true),
            // An hourly refresh that has moved to :02 is the next hour's.
            (
                "moved-to-02",
                "2026-11-20T11:02:00Z",
                "2026-11-20T12:02:00Z",
                false,
            ),
            (
                "moved-to-00",
                "2026-11-20T11:31:40Z",
                "2026-11-20T12:00:00Z",
                true,
            ),
            // Half-hourly after a move: :02 and :32.
            (
                "half-hourly-02",
                "2026-11-20T11:32:00Z",
                "2026-11-20T12:02:00Z",
                true,
            ),
            (
                "half-hourly-32",
                "2026-11-20T11:02:00Z",
                "2026-11-20T11:32:00Z",
                true,
            ),
        ] {
            let (w, stub) = world_collected(name, collected);
            mount_since(&stub, collected, modified(latest));
            let report = probe_at(&w, &stub);
            assert_eq!(exit_status(&report), ExitStatus::Completed, "{name}");
            if warns {
                assert_eq!(report.reason, "REFRESH_MORE_OFTEN", "{name}: {report:?}");
            } else {
                assert_eq!(report.outcome, Severity::Ok, "{name}: {report:?}");
                assert_eq!(report.metadata["result"], "not newer", "{name}");
            }
        }
    }

    #[test]
    fn no_snapshot_of_the_hour_before_is_nothing_to_compare_and_asks_blizzard_nothing() {
        let w = empty_world("no-file");
        let stub = Stub::new();
        stub.token_ok(5);

        let report = probe_at(&w, &stub);

        assert_eq!(report.outcome, Severity::Ok, "{report:?}");
        assert_eq!(stub.requests("GET") + stub.requests("POST"), 0);
        assert!(report.metadata["result"].starts_with("no snapshot"));
    }

    #[test]
    fn a_bronze_file_that_cannot_be_read_is_a_warning_and_asks_blizzard_nothing() {
        let (w, stub) = world("garbage");
        std::fs::write(
            crate::transform::bronze::path(
                &w.config.data_dir,
                crate::transform::test_support::h(11),
            ),
            b"not parquet",
        )
        .unwrap();
        let report = probe_at(&w, &stub);
        assert_eq!(exit_status(&report), ExitStatus::Completed);
        assert_eq!(report.reason, "PROBE_FAILED");
        assert_eq!(report.warnings[0].metadata["cause"], "BRONZE_READ_FAILED");
        assert_eq!(stub.requests("GET"), 0);
    }

    #[test]
    fn whatever_it_meets_is_a_warning_and_never_a_failure() {
        for (name, template, cause) in [
            (
                "server-error",
                ResponseTemplate::new(500),
                "BLIZZARD_UNEXPECTED_STATUS",
            ),
            ("busy", ResponseTemplate::new(503), "BLIZZARD_BUSY"),
            ("refused", ResponseTemplate::new(403), "BLIZZARD_REFUSED"),
            (
                "no-header",
                ResponseTemplate::new(200).set_body_string("{}"),
                "LAST_MODIFIED_UNUSABLE",
            ),
        ] {
            let (w, stub) = world(name);
            mount(&stub, template);
            let report = probe_at(&w, &stub);

            assert_eq!(
                exit_status(&report),
                ExitStatus::Completed,
                "{name}: {report:?}"
            );
            assert_eq!(report.reason, "PROBE_FAILED", "{name}");
            assert_eq!(report.warnings[0].metadata["cause"], cause, "{name}");
        }
    }

    #[test]
    fn a_refused_token_is_a_warning_too() {
        let w = empty_world("token");
        w.snapshot_modified(11, &[l(1, 100, 1)], Some(COLLECTED));
        let stub = Stub::new();
        stub.token_status(401);
        let report = probe_at(&w, &stub);
        assert_eq!(exit_status(&report), ExitStatus::Completed, "{report:?}");
        assert_eq!(report.reason, "PROBE_FAILED");
        assert_eq!(stub.requests("GET"), 0);
    }

    #[test]
    fn blizzard_not_answering_is_a_warning() {
        let (w, stub) = world("slow");
        mount(
            &stub,
            modified("2026-11-20T12:01:10Z").set_delay(Duration::from_millis(600)),
        );
        let clock = FakeClock::at(AT_1205);
        let blizzard = Blizzard::with_timeouts(
            stub.endpoints(),
            crate::collect::blizzard::Timeouts {
                snapshot: Duration::from_millis(100),
                other: Duration::from_millis(100),
            },
        );
        let report = run_with(&w.config, &clock, &blizzard);
        assert_eq!(report.reason, "PROBE_FAILED");
        assert_eq!(report.warnings[0].metadata["cause"], "BLIZZARD_TIMEOUT");
        assert_eq!(exit_status(&report), ExitStatus::Completed);
    }

    #[test]
    fn the_probe_writes_no_bronze_takes_no_lock_waits_for_none_and_caches_no_token() {
        let (w, stub) = world("quiet");
        mount(&stub, modified("2026-11-20T12:01:10Z"));
        // Another job holds the lock throughout.
        let held_by = FakeClock::at(AT_1205);
        let _held = lock::acquire(&w.config.lock_file, Duration::ZERO, &held_by).unwrap();
        let before = bronze_files(&w);
        let clock = FakeClock::at(AT_1205);

        let report = run(&w.config, &clock, stub.endpoints());

        assert_eq!(report.reason, "REFRESH_MORE_OFTEN");
        assert!(clock.slept().is_empty(), "it waits for nothing");
        assert_eq!(bronze_files(&w), before, "no bronze file written");
        assert!(!w.config.data_dir.join("state/blizzard-token.json").exists());
    }

    // 5.3.7: `dp probe` writes nothing a deploy changes, so it runs neither guard,
    // whatever the state and the image, and on a lake at any level.
    #[test]
    fn the_probe_runs_neither_guard() {
        for (what, run_context, _, _) in
            crate::guard::fixture::refusals(&std::env::temp_dir().join("dp-probe-guards"))
        {
            let (mut w, stub) = world("no-guards");
            mount(&stub, modified("2026-11-20T12:01:10Z"));
            w.config.run = run_context;
            let clock = FakeClock::at(AT_1205);
            let report = run(&w.config, &clock, stub.endpoints());
            assert_eq!(report.reason, "REFRESH_MORE_OFTEN", "{what}: {report:?}");
            assert!(clock.slept().is_empty(), "{what}");
        }
    }

    #[test]
    fn the_probes_requests_take_the_other_timeout_and_never_the_snapshots() {
        // 5.4.1: the snapshot's 60 s is the hourly poll's; the probe's two
        // requests are cut at the other HTTP timeout.
        assert_eq!(Timeouts::SETTINGS.other, Duration::from_secs(10));
        let (w, stub) = world("other-timeout");
        mount(
            &stub,
            modified("2026-11-20T12:01:10Z").set_delay(Duration::from_millis(600)),
        );
        let blizzard = Blizzard::with_timeouts(
            stub.endpoints(),
            Timeouts {
                snapshot: Duration::from_secs(5),
                other: Duration::from_millis(100),
            },
        );
        let report = run_with(&w.config, &FakeClock::at(AT_1205), &blizzard);
        assert_eq!(report.reason, "PROBE_FAILED");
        assert_eq!(report.warnings[0].metadata["cause"], "BLIZZARD_TIMEOUT");
    }

    #[test]
    fn a_failed_request_is_not_retried_and_a_blip_is_the_same_warning() {
        // G51: one request, whatever the answer.
        for (name, status) in [("once-503", 503), ("once-429", 429), ("once-500", 500)] {
            let (w, stub) = world(name);
            mount(&stub, ResponseTemplate::new(status));
            let clock = FakeClock::at(AT_1205);
            let report = run(&w.config, &clock, stub.endpoints());
            assert_eq!(report.reason, "PROBE_FAILED", "{name}");
            assert_eq!(stub.requests("GET"), 1, "{name}");
            assert!(clock.slept().is_empty(), "{name}: no backoff");
        }
    }

    #[test]
    fn a_200_whose_body_never_ends_is_dropped_unread_and_the_probe_completes() {
        // D47.8: the header is read and the body never is.
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nlast-modified: {}\r\ncontent-length: 10000000000\r\n\r\n{{\"auctions\":[",
                http_date("2026-11-20T12:01:10Z")
            );
            socket.write_all(head.as_bytes()).unwrap();
            std::thread::sleep(Duration::from_secs(5));
        });
        let (w, stub) = world("endless");
        let endpoints = Endpoints {
            oauth: stub.endpoints().oauth,
            api: format!("http://{address}"),
        };
        let started = std::time::Instant::now();

        let report = run(&w.config, &FakeClock::at(AT_1205), endpoints);

        assert!(started.elapsed() < Duration::from_secs(3), "body was read");
        assert_eq!(report.reason, "REFRESH_MORE_OFTEN", "{report:?}");
    }

    #[test]
    fn a_200_with_no_last_modified_is_a_failed_probe() {
        // G51, D47.10
        let (w, stub) = world("no-last-modified");
        mount(&stub, ResponseTemplate::new(200).set_body_string("{}"));
        let report = probe_at(&w, &stub);
        assert_eq!(report.reason, "PROBE_FAILED");
        assert_eq!(
            report.warnings[0].metadata["cause"],
            "LAST_MODIFIED_UNUSABLE"
        );
        assert_eq!(exit_status(&report), ExitStatus::Completed);
    }

    #[test]
    fn the_probe_carries_nothing_but_its_own_warnings_and_names_each_code_once() {
        let (w, stub) = world("one-warning");
        mount(&stub, modified("2026-11-20T12:01:10Z"));
        let report = probe_at(&w, &stub);
        assert_eq!(report.metadata["warnings"], "REFRESH_MORE_OFTEN");
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(report.warnings[0].metadata["hour"], "2026-11-20T11");
    }

    #[test]
    fn a_cached_token_is_neither_used_nor_changed_and_the_data_folder_is_untouched() {
        // D48.6, D48.7: the probe takes a token of its own.
        let (w, stub) = world("cached");
        mount(&stub, modified("2026-11-20T12:01:10Z"));
        let cache = w.config.data_dir.join("state/blizzard-token.json");
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::write(&cache, "a cached token").unwrap();
        let before = everything(&w.config.data_dir);

        let report = probe_at(&w, &stub);

        assert_eq!(report.reason, "REFRESH_MORE_OFTEN", "{report:?}");
        assert_eq!(std::fs::read(&cache).unwrap(), b"a cached token");
        assert_eq!(everything(&w.config.data_dir), before);
        assert_eq!(stub.requests("POST"), 1, "a token of its own");
    }

    /// A local address that refuses connections: a port nothing listens on.
    fn refusing() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{address}")
    }

    fn probing(w: &World, endpoints: Endpoints) -> Report {
        let short = Duration::from_secs(2);
        let blizzard = Blizzard::with_timeouts(
            endpoints,
            Timeouts {
                snapshot: short,
                other: short,
            },
        );
        run_with(&w.config, &FakeClock::at(AT_1205), &blizzard)
    }

    #[test]
    fn a_token_endpoint_that_cannot_be_reached_is_a_failed_probe_with_exit_0() {
        // G58, D48.2
        let (w, stub) = world("token-unreachable");
        mount(&stub, modified("2026-11-20T12:01:10Z"));
        let endpoints = Endpoints {
            oauth: refusing(),
            api: stub.endpoints().api,
        };

        let report = probing(&w, endpoints);

        assert_eq!(report.reason, "PROBE_FAILED", "{report:?}");
        assert_eq!(exit_status(&report), ExitStatus::Completed);
        assert_eq!(
            stub.requests("GET"),
            0,
            "no snapshot request without a token"
        );
    }

    #[test]
    fn blizzard_that_cannot_be_reached_is_a_failed_probe_with_exit_0() {
        // G59, D48.3
        let (w, stub) = world("blizzard-unreachable");
        let endpoints = Endpoints {
            oauth: stub.endpoints().oauth,
            api: refusing(),
        };

        let report = probing(&w, endpoints);

        assert_eq!(report.reason, "PROBE_FAILED", "{report:?}");
        assert_eq!(exit_status(&report), ExitStatus::Completed);
        assert_eq!(stub.requests("POST"), 1, "the token was taken first");
    }

    #[test]
    fn a_probe_that_ran_ends_with_its_total_seconds_on_the_final_line() {
        // D48.9: the job's total is on the report the process logs last.
        let (w, stub) = world("total");
        mount(&stub, modified("2026-11-20T12:01:10Z"));
        let clock = FakeClock::at(AT_1205);
        let blizzard = Blizzard::new(stub.endpoints());

        let (report, log) = crate::test_support::logging(|| {
            let report = crate::bound::totalled(&clock, || run_with(&w.config, &clock, &blizzard));
            report.log();
            report
        });

        assert_eq!(report.reason, "REFRESH_MORE_OFTEN");
        assert!(report.metadata.contains_key("total_seconds"), "{report:?}");
        let last = log.lines().rev().find(|l| !l.trim().is_empty()).unwrap();
        assert!(last.contains("total_seconds"), "{last}");
    }

    /// Every file under `dir`, with its size.
    fn everything(dir: &std::path::Path) -> Vec<(String, u64)> {
        fn walk(dir: &std::path::Path, found: &mut Vec<(String, u64)>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    walk(&entry.path(), found);
                } else {
                    found.push((entry.path().display().to_string(), meta.len()));
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, &mut found);
        found.sort();
        found
    }

    fn bronze_files(w: &World) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(bronze_dir(&w.config.data_dir))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}
