//! The `dp` binary's command line: the exit status of what is typed wrongly
//! and of what is asked for (`docs/5.4.1-configuration.md`, 1.10's exit
//! statuses).

use std::process::{Command, Output};

fn dp(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dp"))
        .args(args)
        // The command line is refused before any setting is read.
        .env_clear()
        .output()
        .expect("the dp binary runs")
}

#[test]
fn bad_flag_exits_64() {
    for args in [&["--bogus"][..], &["hourly", "--bogus"], &["bogus"], &[]] {
        let output = dp(args);
        assert_eq!(output.status.code(), Some(64), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}: it says what is wrong");
    }
}

#[test]
fn help_and_version_are_answers_and_exit_0() {
    for args in [&["--help"][..], &["--version"], &["hourly", "--help"]] {
        assert_eq!(dp(args).status.code(), Some(0), "{args:?}");
    }
    let help = String::from_utf8(dp(&["--help"]).stdout).unwrap();
    assert!(help.contains("75"), "the help lists the exit statuses");
}

#[test]
fn migrate_needs_its_options_and_no_secret() {
    // 5.3.7 *What each hook does*: `--expect SUM --record FILE`, or `--check`.
    for args in [
        &["migrate"][..],
        &["migrate", "--expect", "no catalog"],
        &["migrate", "--check", "--record", "x"],
        &["migrate", "--expect", "nonsense", "--record", "x"],
    ] {
        assert_eq!(dp(args).status.code(), Some(64), "{args:?}");
    }

    // With only the data folder set, `--check` of a lake with no catalog is
    // behind: exit 2 for the level, not for a missing secret setting, and it
    // makes nothing.
    let dir = std::env::temp_dir().join(format!("dp-cli-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let output = Command::new(env!("CARGO_BIN_EXE_dp"))
        .args(["migrate", "--check"])
        .env_clear()
        .env("DP_DATA_DIR", &dir)
        .output()
        .expect("the dp binary runs");
    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(log.contains("LAKE_NOT_AT_IMAGE_LEVEL"), "{log}");
    assert!(!log.contains("MISSING_SETTING"), "{log}");
    assert!(!dir.exists());
}
