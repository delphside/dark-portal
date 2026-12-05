//! The command line: one subcommand per job
//! (`docs/5.1.1-architecture.md`).

use clap::{Parser, Subcommand};

use crate::bound;
use crate::collect::{self, Clock, Endpoints, SystemClock};
use crate::config::Config;
use crate::error::Report;
use crate::migrate::{self, MigrateArgs};
use crate::{daily, export, hourly, items, probe, transform};

/// The exit statuses, for `--help` (1.10, *What a script's exit status
/// means*).
const EXIT_STATUSES: &str = "Exit statuses:
  0   completed
  1   stopped on a business error
  2   stopped on a fundamental error, such as a missing setting or a full disk
  3   completed with errors, which the next run repeats
  64  usage error
  70  unexpected error
  75  temporary failure, such as a late snapshot or the lock held; retry";

/// `dp`: collects the auction house and keeps its history.
#[derive(Debug, Parser)]
#[command(name = "dp", version, about, after_help = EXIT_STATUSES)]
pub struct Cli {
    /// The job to run.
    #[command(subcommand)]
    pub command: Command,
}

/// The jobs `dp` runs.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// The hourly run: collect, items, transform and export, in that order.
    Hourly,
    /// Collect the current hour's snapshot into bronze.
    Collect,
    /// Fetch item data for item IDs new to bronze.
    Items,
    /// Process every bronze hour after the high-water mark.
    Transform,
    /// Write the export: every committed hour within the hourly keep that it lacks.
    Export,
    /// Close the day, push to the bucket, delete what is past its keep and
    /// retry items that answered 404.
    Daily,
    /// Once a day, ask Blizzard when the snapshot was last refreshed and warn
    /// where it is refreshed more often than hourly.
    Probe,
    /// Migrate the lake, or check that it is at this image's migration level:
    /// the deploy's `migrate` and `smoke` hooks run it, and no other command
    /// migrates.
    Migrate(MigrateArgs),
}

impl Command {
    /// The name the command is typed as.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Hourly => "hourly",
            Command::Collect => "collect",
            Command::Items => "items",
            Command::Transform => "transform",
            Command::Export => "export",
            Command::Daily => "daily",
            Command::Probe => "probe",
            Command::Migrate(_) => "migrate",
        }
    }
}

/// Runs a command. Each reads its settings first: a missing or malformed one
/// stops it as *fundamental*, exit `2`.
pub fn run(command: Command) -> Report {
    run_timed(command, &SystemClock)
}

/// [`run`], its total time taken by `clock`: on the report of a job that stopped
/// at its settings as on any other.
fn run_timed(command: Command, clock: &dyn Clock) -> Report {
    bound::totalled(clock, || run_with_settings(command))
}

fn run_with_settings(command: Command) -> Report {
    // `dp migrate` reads no secret setting: it does not read `Config`.
    if let Command::Migrate(args) = &command {
        return migrate::run(args, &SystemClock);
    }
    match Config::from_env() {
        Ok(config) => match command {
            Command::Migrate(_) => unreachable!("handled above"),
            Command::Hourly => hourly::run(&config, &SystemClock),
            Command::Collect => collect::run(&config, &SystemClock, Endpoints::blizzard()),
            Command::Items => items::run(&config, &SystemClock, Endpoints::blizzard()),
            Command::Transform => transform::run(&config, &SystemClock),
            Command::Export => export::run(&config, &SystemClock),
            Command::Daily => daily::run(&config, &SystemClock, Endpoints::blizzard()),
            Command::Probe => probe::run(&config, &SystemClock, Endpoints::blizzard()),
        },
        Err(report) => *report,
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;
    use crate::error::{ExitStatus, exit_status};

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn each_subcommand_parses_by_its_name() {
        for command in [
            Command::Hourly,
            Command::Collect,
            Command::Items,
            Command::Transform,
            Command::Export,
            Command::Daily,
            Command::Probe,
        ] {
            let cli = Cli::try_parse_from(["dp", command.name()]).unwrap();
            assert_eq!(cli.command, command);
        }
    }

    #[test]
    fn an_unknown_subcommand_or_none_is_refused() {
        assert!(Cli::try_parse_from(["dp", "bogus"]).is_err());
        assert!(Cli::try_parse_from(["dp"]).is_err());
    }

    #[test]
    fn each_command_stops_on_a_missing_setting_as_fundamental() {
        // The test process has no DP_ settings, so the command stops at its
        // configuration.
        if std::env::var_os("DP_DATA_DIR").is_some() {
            return;
        }
        let check = Cli::try_parse_from(["dp", "migrate", "--check"])
            .unwrap()
            .command;
        for command in [
            Command::Hourly,
            Command::Collect,
            Command::Items,
            Command::Transform,
            Command::Export,
            Command::Daily,
            Command::Probe,
            check,
        ] {
            let name = command.name();
            let report = run(command);
            assert!(
                report.metadata.contains_key("total_seconds"),
                "{name}: every job's report has its total time",
            );
            assert_eq!(report.reason, "MISSING_SETTING", "{name}");
            assert_eq!(exit_status(&report), ExitStatus::Fundamental, "{name}");
        }
    }

    // 5.3.7 *What each hook does*: `--expect SUM --record FILE`, or `--check`.
    #[test]
    fn migrate_takes_expect_and_record_together_or_check_alone() {
        let sum = "no catalog";
        let parse = |args: &[&str]| {
            let mut all = vec!["dp", "migrate"];
            all.extend_from_slice(args);
            Cli::try_parse_from(all)
        };
        assert!(parse(&["--expect", sum, "--record", "/x/migrate.json"]).is_ok());
        assert!(parse(&["--check"]).is_ok());
        // Neither, or half of the pair, or both kinds: a usage error.
        assert!(parse(&[]).is_err());
        assert!(parse(&["--expect", sum]).is_err());
        assert!(parse(&["--record", "/x/migrate.json"]).is_err());
        assert!(parse(&["--check", "--expect", sum, "--record", "/x"]).is_err());
        assert!(parse(&["--check", "--record", "/x"]).is_err());
        // A SUM that is neither `no catalog` nor a checksum is refused.
        assert!(parse(&["--expect", "nonsense", "--record", "/x"]).is_err());
    }
}
