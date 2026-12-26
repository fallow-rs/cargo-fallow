//! The git churn of each file: commits, lines and a recency weight, from
//! `git log --numstat`.

use std::collections::BTreeMap;
use std::io::{self, BufRead};
use std::path::Path;

use crate::diff::{is_shallow, stream_git};
use crate::error::{CliError, ErrorCode};

/// A commit of this age in days has half the weight of a commit of today.
/// The same half-life as fallow for JavaScript.
const HALF_LIFE_DAYS: f64 = 90.0;
/// The seconds in a day.
const DAY_SECONDS: f64 = 86_400.0;
/// The ratio of recent to older commits over which the churn accelerates.
const ACCELERATING_RATIO: f64 = 1.5;
/// The ratio of recent to older commits under which the churn cools.
const COOLING_RATIO: f64 = 0.67;

/// The churn of one file in the window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileChurn {
    /// The commits that changed the file.
    pub commits: u32,
    /// The sum of the recency weight of each commit.
    pub weighted_commits: f64,
    /// The added lines.
    pub lines_added: u32,
    /// The deleted lines.
    pub lines_deleted: u32,
    /// The commits in the newer half of the history window.
    pub recent_commits: u32,
    /// The commits in the older half of the history window.
    pub older_commits: u32,
}

/// The churn of the workspace.
#[derive(Debug, Clone, Default)]
pub struct Churn {
    /// The churn of each file, keyed by the path relative to the workspace
    /// root.
    pub files: BTreeMap<String, FileChurn>,
    /// True when the repository is a shallow clone, so the history is cut.
    pub shallow_clone: bool,
}

/// The `--since` value as a git date: `6m`, `90d`, `2w`, `1y` or an ISO date
/// `2025-06-01`.
pub fn git_since(value: &str) -> Result<String, CliError> {
    let invalid = || {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`--since {value}` is not a duration or a date"),
        )
        .with_help("Give a number with `d`, `w`, `m` or `y`, for example `6m` or `90d`, or a date such as `2025-06-01`.")
    };
    if iso_date(value).is_some() {
        return Ok(value.to_owned());
    }
    let unit = value.chars().last().ok_or_else(invalid)?;
    let count: u32 = value[..value.len() - unit.len_utf8()]
        .parse()
        .map_err(|_| invalid())?;
    let name = match unit {
        'd' => "days",
        'w' => "weeks",
        'm' => "months",
        'y' => "years",
        _ => return Err(invalid()),
    };
    if count == 0 {
        return Err(invalid());
    }
    Ok(format!("{count}.{name}.ago"))
}

fn iso_date(value: &str) -> Option<(i64, i64, i64)> {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || !bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    {
        return None;
    }
    let year = value[..4].parse::<i64>().ok()?;
    let month = value[5..7].parse().ok()?;
    let day = value[8..].parse().ok()?;
    let last = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    (1..=last).contains(&day).then_some((year, month, day))
}

/// Reads the churn of the Rust files under `root` since `since`, a git date.
/// `now` is the time of the run and `start` is the start of the window, both
/// in seconds since the Unix epoch. A shallow clone gives no churn: its
/// history is cut, so the counts are wrong.
pub fn read(root: &Path, since: &str, now: u64, start: u64) -> Result<Churn, String> {
    if is_shallow(root) {
        return Ok(Churn {
            files: BTreeMap::new(),
            shallow_clone: true,
        });
    }
    let files = read_with_pathspecs(root, since, now, start, &[":(glob)**/*.rs"])?;
    Ok(Churn {
        files,
        shallow_clone: false,
    })
}

/// Reads the churn of specific `paths` under `root` since `since`, a git date.
/// Each path uses a literal git pathspec so glob characters match verbatim.
pub fn read_paths(
    root: &Path,
    since: &str,
    now: u64,
    start: u64,
    paths: &[&str],
) -> Result<BTreeMap<String, FileChurn>, String> {
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let specs: Vec<String> = paths
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    let spec_refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    read_with_pathspecs(root, since, now, start, &spec_refs)
}

fn read_with_pathspecs(
    root: &Path,
    since: &str,
    now: u64,
    start: u64,
    pathspecs: &[&str],
) -> Result<BTreeMap<String, FileChurn>, String> {
    let since_arg = format!("--since={since}");
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "log",
        since_arg.as_str(),
        "--full-history",
        "--no-merges",
        "--no-renames",
        "--relative",
        "--numstat",
        "-z",
        "--format=%x1e%ct",
        "--",
    ];
    args.extend_from_slice(pathspecs);
    stream_git(root, &args, |reader| parse_log_reader(reader, now, start))
}

/// Reads `git log --numstat -z --format=%x1e%ct` output from a buffered
/// stream. Each field ends with a NUL byte, so a path keeps each character,
/// also a tab or a quote.
pub fn parse_log_reader(
    reader: &mut impl BufRead,
    now: u64,
    start: u64,
) -> io::Result<BTreeMap<String, FileChurn>> {
    let mut files: BTreeMap<String, FileChurn> = BTreeMap::new();
    let window_middle = (now > start).then(|| start + (now - start) / 2);
    let mut current: Option<(f64, Option<bool>)> = None;
    let mut record = Vec::new();
    loop {
        record.clear();
        let read = reader.read_until(b'\0', &mut record)?;
        if read == 0 {
            break;
        }
        let raw = record.strip_suffix(b"\0").unwrap_or(&record);
        let field = trim_leading_lf(raw);
        if let Some(header) = field.strip_prefix(b"\x1e") {
            current = parse_u64_ascii(header).map(|time| {
                let age_days = now.saturating_sub(time) as f64 / DAY_SECONDS;
                let weight = 0.5_f64.powf(age_days / HALF_LIFE_DAYS);
                let is_recent = window_middle.map(|middle| time > middle);
                (weight, is_recent)
            });
            continue;
        }
        let Some((weight, is_recent)) = current else {
            continue;
        };
        let Some((added, deleted, path_bytes)) = split_numstat(field) else {
            continue;
        };
        // A binary file has `-` for the counts.
        let lines_added = parse_u32_ascii(added).unwrap_or(0);
        let lines_deleted = parse_u32_ascii(deleted).unwrap_or(0);
        let path = String::from_utf8_lossy(path_bytes);
        let entry = if let Some(entry) = files.get_mut(path.as_ref()) {
            entry
        } else {
            files.entry(path.into_owned()).or_default()
        };
        entry.commits += 1;
        entry.weighted_commits += weight;
        entry.lines_added += lines_added;
        entry.lines_deleted += lines_deleted;
        match is_recent {
            Some(true) => entry.recent_commits += 1,
            Some(false) => entry.older_commits += 1,
            None => {}
        }
    }
    Ok(files)
}

/// Reads `git log --numstat -z --format=%x1e%ct` output from a string.
#[cfg(test)]
fn parse_log(text: &str, now: u64, start: u64) -> BTreeMap<String, FileChurn> {
    let mut cursor = io::Cursor::new(text.as_bytes());
    parse_log_reader(&mut cursor, now, start).unwrap_or_default()
}

fn trim_leading_lf(mut bytes: &[u8]) -> &[u8] {
    while let Some(rest) = bytes.strip_prefix(b"\n") {
        bytes = rest;
    }
    bytes
}

fn split_numstat(field: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let first = field.iter().position(|&byte| byte == b'\t')?;
    let rest = &field[first + 1..];
    let second = rest.iter().position(|&byte| byte == b'\t')?;
    Some((&field[..first], &rest[..second], &rest[second + 1..]))
}

fn parse_u64_ascii(bytes: &[u8]) -> Option<u64> {
    std::str::from_utf8(bytes).ok()?.trim().parse::<u64>().ok()
}

fn parse_u32_ascii(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes).ok()?.parse::<u32>().ok()
}

/// The start of the window of a `--since` value, in seconds since the Unix
/// epoch, or `None` for a value that is not valid. A month counts 30 days and
/// a year 365 days, the same as git.
pub fn window_start(value: &str, now: u64) -> Option<u64> {
    if let Some((year, month, day)) = iso_date(value) {
        let seconds = days_from_civil(year, month, day).checked_mul(86_400)?;
        return u64::try_from(seconds).ok();
    }
    let unit = value.chars().last()?;
    let count: u64 = value[..value.len() - unit.len_utf8()].parse().ok()?;
    let days = match unit {
        'd' => 1,
        'w' => 7,
        'm' => 30,
        'y' => 365,
        _ => return None,
    };
    Some(now.saturating_sub(count.saturating_mul(days).saturating_mul(86_400)))
}

/// The day count since 1970-01-01 of a calendar date, from the algorithm of
/// Howard Hinnant.
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The direction of the churn: the commits in the newer half of the window
/// against the commits in the older half.
pub fn trend(recent: u32, older: u32) -> &'static str {
    if recent == 0 && older == 0 {
        return "stable";
    }
    if older == 0 {
        return if recent > 1 { "accelerating" } else { "stable" };
    }
    let ratio = f64::from(recent) / f64::from(older);
    if ratio > ACCELERATING_RATIO {
        "accelerating"
    } else if ratio < COOLING_RATIO {
        "cooling"
    } else {
        "stable"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_values_become_git_dates() {
        assert_eq!(git_since("6m").ok().as_deref(), Some("6.months.ago"));
        assert_eq!(git_since("90d").ok().as_deref(), Some("90.days.ago"));
        assert_eq!(git_since("2w").ok().as_deref(), Some("2.weeks.ago"));
        assert_eq!(git_since("1y").ok().as_deref(), Some("1.years.ago"));
        assert_eq!(git_since("2025-06-01").ok().as_deref(), Some("2025-06-01"));
        for date in ["2000-02-29", "2024-02-29", "2025-04-30", "2025-12-31"] {
            assert_eq!(git_since(date).ok().as_deref(), Some(date));
            assert!(window_start(date, 0).is_some());
        }
        for date in [
            "2025-00-01",
            "2025-13-01",
            "2025-02-30",
            "2025-99-99",
            "2025-01-00",
            "2025-04-31",
            "2025-02-29",
            "2100-02-29",
        ] {
            assert!(git_since(date).is_err(), "{date}");
            assert_eq!(window_start(date, 0), None, "{date}");
        }
        for bad in ["", "m", "0d", "6x", "-1d", "2025-6-1", "6 m"] {
            assert!(git_since(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_log_gives_commits_lines_and_weights() {
        let now = 1_000 * 86_400;
        let start = now - 180 * 86_400;
        let half_life_ago = now - 90 * 86_400;
        let log = format!(
            "\u{1e}{now}\0\n3\t1\ta.rs\0-\t-\timage.png\0\u{1e}{half_life_ago}\0\n2\t0\ta.rs\01\t1\tdir/b\tc \"d\".rs\0"
        );
        let files = parse_log(&log, now, start);
        let a = &files["a.rs"];
        assert_eq!((a.commits, a.lines_added, a.lines_deleted), (2, 5, 1));
        assert_eq!((a.recent_commits, a.older_commits), (1, 1));
        assert!((a.weighted_commits - 1.5).abs() < 1e-9, "{a:?}");
        assert_eq!(files["image.png"].lines_added, 0);
        assert_eq!(files["dir/b\tc \"d\".rs"].commits, 1, "{files:?}");
    }

    #[test]
    fn the_window_start_follows_the_since_value() {
        let now = 100 * 86_400;
        assert_eq!(window_start("10d", now), Some(90 * 86_400));
        assert_eq!(window_start("1w", now), Some(93 * 86_400));
        assert_eq!(window_start("2025-06-01", now), Some(1_748_736_000));
        assert_eq!(window_start("1970-01-01", now), Some(0));
        assert_eq!(window_start("6x", now), None);
    }

    #[test]
    fn the_trend_compares_the_halves_of_the_window() {
        assert_eq!(trend(0, 0), "stable");
        assert_eq!(trend(3, 0), "accelerating");
        assert_eq!(trend(1, 3), "cooling");
        assert_eq!(trend(1, 1), "stable");
        assert_eq!(trend(2, 2), "stable");
        assert_eq!(trend(1, 0), "stable");
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        clippy::expect_used,
        reason = "the test builds a temporary git repository with a reverted merge branch"
    )]
    fn full_history_keeps_reverted_branch_commits() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let root = dir.path();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-C"])
                .arg(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(root.join("src")).expect("create src");
        std::fs::write(root.join("src/lib.rs"), "pub fn f() -> u32 { 1 }\n").expect("write lib");
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        // Side branch edits src/lib.rs, reverts the edit, and adds a doc file.
        git(&["checkout", "-q", "-b", "side"]);
        std::fs::write(root.join("src/lib.rs"), "pub fn f() -> u32 { 2 }\n").expect("edit 1");
        git(&["commit", "-q", "-am", "edit 1"]);
        std::fs::write(root.join("src/lib.rs"), "pub fn f() -> u32 { 1 }\n").expect("revert");
        git(&["commit", "-q", "-am", "revert"]);
        std::fs::write(root.join("side.md"), "note\n").expect("write side.md");
        git(&["add", "side.md"]);
        git(&["commit", "-q", "-m", "side doc"]);

        // Main adds a doc file and merges side with --no-ff so HEAD matches
        // main's src/lib.rs (TREESAME with first parent).
        git(&["checkout", "-q", "main"]);
        std::fs::write(root.join("main.md"), "note\n").expect("write main.md");
        git(&["add", "main.md"]);
        git(&["commit", "-q", "-m", "main doc"]);
        git(&["merge", "-q", "--no-ff", "side", "-m", "merge side"]);

        let now = crate::hotspots::now();
        let start = window_start("1y", now).unwrap_or(0);
        let churn = read(root, "1.years.ago", now, start).expect("read churn");
        assert_eq!(churn.files["src/lib.rs"].commits, 3);
    }
}
