//! Attaches file scores, hotspots and trends to a [`CheckReport`], and renders
//! them for a person.

use std::fmt::Write as _;
use std::path::Path;

use crate::check::report::CheckReport;
use crate::console::{self, printable};
use crate::error::CliError;
use crate::hotspots::{self, FileScore, HealthArgs, snapshot};

/// The number of rows of each list in the human text.
const HUMAN_ROWS: usize = 10;

/// Adds the parts of the flags to the report: the file scores, the hotspots
/// and the trend, and writes the snapshot. The trend reads the old snapshot
/// before the run writes a new one.
pub fn attach(
    mut report: CheckReport,
    root: &Path,
    args: &HealthArgs,
    scores: Option<Vec<FileScore>>,
    churn: Option<hotspots::PreloadedChurn>,
) -> Result<CheckReport, CliError> {
    if args.hotspots {
        let (ranked, summary) =
            hotspots::rank(root, args, scores.as_deref().unwrap_or_default(), churn)?;
        report.hotspots = Some(ranked);
        report.hotspot_summary = Some(summary);
    }
    if args.file_scores {
        report.file_scores = scores;
    }
    let trend = args.trend || args.trend_from.is_some();
    if !trend && args.save_snapshot.is_none() {
        return Ok(report);
    }
    let now = hotspots::now();
    let current = snapshot::of_run(
        root,
        snapshot::Run {
            health: report.health.as_ref(),
            total_issues: report.total_issues,
            checks: report
                .checks
                .iter()
                .map(|name| name.as_str().to_owned())
                .collect(),
            scoped: report.changed_since.is_some()
                || report.packages.is_some()
                || report.baseline.is_some(),
        },
        now,
    );
    if trend {
        let previous = match &args.trend_from {
            Some(path) => Some((snapshot::load(path)?, 1)),
            None => snapshot::newest(root),
        };
        match previous {
            Some((previous, count)) => {
                report.health_trend = Some(snapshot::trend(&previous, &current, count));
            }
            None => console::warn(&format!(
                "`--trend` found no snapshot in `{}`. Run with `--save-snapshot` first.",
                snapshot::FOLDER
            )),
        }
    }
    if let Some(given) = &args.save_snapshot {
        snapshot::save(root, given, now, &current)?;
    }
    Ok(report)
}

/// The text of the file scores, the hotspots and the trend for a person.
pub fn human(report: &CheckReport) -> String {
    let mut text = String::new();
    if let (Some(hotspots), Some(summary)) = (&report.hotspots, &report.hotspot_summary) {
        let _ = writeln!(
            text,
            "Hotspots (since {}, {} or more commits): {} {}",
            printable(&summary.since),
            summary.min_commits,
            hotspots.len(),
            if hotspots.len() == 1 { "file" } else { "files" }
        );
        for hotspot in hotspots.iter().take(HUMAN_ROWS) {
            let _ = writeln!(
                text,
                "  {:>5.1}  {}  {} commits, density {:.2}, {}",
                hotspot.score,
                printable(&hotspot.path),
                hotspot.commits,
                hotspot.complexity_density,
                hotspot.trend
            );
        }
    }
    if let Some(scores) = &report.file_scores {
        let _ = writeln!(text, "File scores, the least maintainable first:");
        for score in scores.iter().take(HUMAN_ROWS) {
            let _ = writeln!(
                text,
                "  {:>5.1}  {}  density {:.2}, {} functions",
                score.maintainability_index,
                printable(&score.path),
                score.complexity_density,
                score.function_count
            );
        }
    }
    if let Some(trend) = &report.health_trend {
        let _ = writeln!(
            text,
            "Trend against the snapshot of {}: {}",
            printable(&trend.compared_to.timestamp),
            trend.overall_direction
        );
        for metric in &trend.metrics {
            let _ = writeln!(
                text,
                "  {} {} -> {} ({:+}, {})",
                printable(&metric.name),
                metric.previous,
                metric.current,
                metric.delta,
                metric.direction
            );
        }
    }
    text
}
