//! Product settings of the *collection* area
//! (`docs/5.4.1-configuration.md`).

use std::time::Duration;

/// "region and namespace": the region collected, EU.
pub const REGION: &str = "eu";

/// "region and namespace": the dynamic namespace, `dynamic-eu`.
pub const NAMESPACE: &str = "dynamic-eu";

/// "item data namespace and locale": the static namespace, `static-eu`.
pub const ITEM_NAMESPACE: &str = "static-eu";

/// "item data namespace and locale": the locale, `en_GB`.
pub const ITEM_LOCALE: &str = "en_GB";

/// "hourly timer start": the minute past each hour the hourly timer starts, :35.
pub const HOURLY_TIMER_START_MINUTE: u32 = 35;

/// "poll interval": 2 minutes.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2 * 60);

/// "retry window": retries end at this minute past the next hour, :25.
pub const RETRY_WINDOW_END_MINUTE: u32 = 25;

/// "retry backoff": the first wait, 30 seconds.
pub const RETRY_BACKOFF_INITIAL: Duration = Duration::from_secs(30);

/// "retry backoff": the wait doubles up to this, 5 minutes.
pub const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);

/// "HTTP timeout": 60 seconds for a snapshot.
pub const HTTP_TIMEOUT_SNAPSHOT: Duration = Duration::from_secs(60);

/// "HTTP timeout": 10 seconds for every other request.
pub const HTTP_TIMEOUT_OTHER: Duration = Duration::from_secs(10);

/// "token margin": a token is renewed this long before it expires, 1 hour.
pub const TOKEN_MARGIN: Duration = Duration::from_secs(60 * 60);

/// "item fetch rate": item requests a second, 50.
pub const ITEM_FETCH_RATE_PER_SECOND: u32 = 50;

/// "item attempts": the requests an item gets in one run, 3.
pub const ITEM_ATTEMPTS: u32 = 3;

/// "refresh time history": the held hours, 24, whose refresh times the usual
/// refresh time is the median of.
pub const REFRESH_TIME_HISTORY: usize = 24;

/// "refresh time tolerance": a refresh this far, 10 minutes, from the usual
/// refresh time is as expected; one further warns `REFRESH_TIME_MOVED`.
pub const REFRESH_TIME_TOLERANCE: Duration = Duration::from_secs(10 * 60);

/// "refresh time least history": the fewest held hours, 6, a usual refresh
/// time is learned from; with fewer there is none and no warning.
pub const REFRESH_TIME_LEAST_HISTORY: usize = 6;

/// "refresh boundary margin": a usual refresh time this near, 5 minutes, to
/// the hour's start or to its end, the margin included, warns
/// `REFRESH_NEAR_HOUR_BOUNDARY`.
pub const REFRESH_BOUNDARY_MARGIN: Duration = Duration::from_secs(5 * 60);

/// "expected refresh interval": the shortest time between one hour's
/// `last-modified` and the next's that is as expected, 50 minutes.
pub const REFRESH_INTERVAL_LEAST: Duration = Duration::from_secs(50 * 60);

/// "expected refresh interval": the longest, 70 minutes.
pub const REFRESH_INTERVAL_MOST: Duration = Duration::from_secs(70 * 60);

/// "longest text": the most bytes a text field of a snapshot listing may have,
/// 32. `time_left`'s longest band is 9.
pub const TEXT_MAX_LENGTH: usize = 32;

/// "smallest snapshot": the least share of the last held hour's listings a
/// snapshot may have, as a percentage, 50. One with fewer is a gap; one with
/// exactly this share is kept.
pub const SNAPSHOT_SHARE_LEAST_PERCENT: u64 = 50;

/// "smallest snapshot run": the hours in a row, 3, each under the share, the
/// third of which is kept as a real drop and becomes the yardstick
/// (`SNAPSHOT_SHRANK`). An empty hour is stepped over, not counted.
pub const SNAPSHOT_TOO_SMALL_RUN: usize = 3;

/// "repeated IDs named": the lowest repeated auction IDs a report names, 5.
pub const REPEATED_IDS_NAMED: usize = 5;

/// "longest quoted value": the most characters of a snapshot value a report
/// quotes, 64.
pub const QUOTED_VALUE_MAX: usize = 64;
